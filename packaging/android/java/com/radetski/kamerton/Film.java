package com.radetski.kamerton;

import android.graphics.ImageFormat;
import android.graphics.Rect;
import android.media.Image;
import android.media.MediaCodec;
import android.media.MediaCodecInfo;
import android.media.MediaExtractor;
import android.media.MediaFormat;
import java.io.IOException;
import java.nio.ByteBuffer;
import java.util.HashMap;
import java.util.Map;

/** Картинка ролика без звука, кадр за кадром. Всеми методами пользуется один поток. */
final class Film {
    /** Сколько ждать очередной кадр, прежде чем признать ролик сломанным. */
    private static final long PATIENCE_NS = 15_000_000_000L;
    private static final long STEP_US = 10_000;

    private final MediaExtractor source = new MediaExtractor();
    private final MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
    private final boolean looped;
    private MediaCodec codec;
    private long lengthUs;
    private long shiftUs;
    private long lastUs;
    private boolean drained;

    Film(String address, String headers, boolean looped, long startMs) throws IOException {
        this.looped = looped;
        try {
            if (address.startsWith("https://")) {
                Map<String, String> map = new HashMap<>();
                String[] parts = headers.split("\n");
                for (int i = 0; i + 1 < parts.length; i += 2) {
                    map.put(parts[i], parts[i + 1]);
                }
                source.setDataSource(address, map);
            } else {
                source.setDataSource(address);
            }
            MediaFormat format = null;
            for (int i = 0; i < source.getTrackCount() && format == null; i++) {
                MediaFormat track = source.getTrackFormat(i);
                if (track.getString(MediaFormat.KEY_MIME).startsWith("video/")) {
                    source.selectTrack(i);
                    format = track;
                }
            }
            if (format == null) {
                throw new IOException("в ролике нет картинки");
            }
            lengthUs = format.containsKey(MediaFormat.KEY_DURATION) ? format.getLong(MediaFormat.KEY_DURATION) : 0;
            format.setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatYUV420Flexible);
            codec = MediaCodec.createDecoderByType(format.getString(MediaFormat.KEY_MIME));
            codec.configure(format, null, null, 0);
            codec.start();
            if (startMs > 0) {
                source.seekTo(startMs * 1000, MediaExtractor.SEEK_TO_PREVIOUS_SYNC);
            }
        } catch (IOException | RuntimeException error) {
            close();
            throw error;
        }
    }

    /** Кадр не раньше from (мс) отдать в Rust и вернуть его время, -1 — ролик кончился. */
    long next(long from, long place) throws IOException {
        long deadline = System.nanoTime() + PATIENCE_NS;
        while (System.nanoTime() < deadline) {
            feed();
            int index = codec.dequeueOutputBuffer(info, STEP_US);
            if (index < 0) {
                continue;
            }
            boolean end = (info.flags & MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0;
            long at = (shiftUs + info.presentationTimeUs) / 1000;
            boolean wanted = info.size > 0 && at >= from;
            if (info.size > 0) {
                lastUs = info.presentationTimeUs;
            }
            try {
                if (wanted) {
                    give(index, place);
                }
            } finally {
                codec.releaseOutputBuffer(index, false);
            }
            if (end) {
                if (!looped || lastUs == 0) {
                    return wanted ? at : -1;
                }
                // Конец показываем вместе с началом следующего круга.
                shiftUs += Math.max(lengthUs, lastUs + 1);
                lastUs = 0;
                codec.flush();
                source.seekTo(0, MediaExtractor.SEEK_TO_PREVIOUS_SYNC);
                drained = false;
            }
            if (wanted) {
                return at;
            }
        }
        throw new IOException("кадра нет слишком долго");
    }

    private void feed() {
        while (!drained) {
            int index = codec.dequeueInputBuffer(0);
            if (index < 0) {
                return;
            }
            int size = source.readSampleData(codec.getInputBuffer(index), 0);
            if (size < 0) {
                codec.queueInputBuffer(index, 0, 0, 0, MediaCodec.BUFFER_FLAG_END_OF_STREAM);
                drained = true;
            } else {
                codec.queueInputBuffer(index, 0, size, source.getSampleTime(), 0);
                source.advance();
            }
        }
    }

    private void give(int index, long place) throws IOException {
        try (Image image = codec.getOutputImage(index)) {
            if (image == null || image.getFormat() != ImageFormat.YUV_420_888) {
                throw new IOException("незнакомый вид кадра");
            }
            Rect crop = image.getCropRect();
            Image.Plane[] planes = image.getPlanes();
            Image.Plane u = planes[1];
            Image.Plane v = planes[2];
            Bridge.onPicture(place, from(planes[0], crop.left, crop.top), from(u, crop.left / 2, crop.top / 2),
                    from(v, crop.left / 2, crop.top / 2), planes[0].getRowStride(), u.getRowStride(), u.getPixelStride(),
                    crop.width(), crop.height());
        }
    }

    /** Плоскость с её первой видимой точки. */
    private static ByteBuffer from(Image.Plane plane, int left, int top) {
        ByteBuffer buffer = plane.getBuffer().duplicate();
        buffer.position(top * plane.getRowStride() + left * plane.getPixelStride());
        return buffer.slice();
    }

    void close() {
        if (codec != null) {
            codec.release();
            codec = null;
        }
        source.release();
    }
}
