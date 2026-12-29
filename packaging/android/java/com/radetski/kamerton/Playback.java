package com.radetski.kamerton;

/** Что сейчас играет. */
final class Playback {
    final boolean present;
    final boolean playing;
    final boolean buffering;
    final String title;
    final String artist;
    final String album;
    final String artwork;
    final long duration;
    final long position;

    Playback(boolean present, boolean playing, boolean buffering, String title, String artist, String album, String artwork,
            long duration, long position) {
        this.present = present;
        this.playing = playing;
        this.buffering = buffering;
        this.title = title;
        this.artist = artist;
        this.album = album;
        this.artwork = artwork;
        this.duration = duration;
        this.position = position;
    }
}
