//! Кадры от декодера телефона. Половина на Java — `Film.java`.

use super::{Frame, Frames, Moving, Plane, to_rgba};
use crate::android::bridge;
use jni::{
    EnvUnowned, jni_sig, jni_str,
    objects::{JByteBuffer, JClass, JObject, JValue},
    refs::Global,
    sys::{jint, jlong},
};
use std::io;

pub fn available() -> bool {
    true
}

/// Чтение прерывается само: у сетевых запросов системы есть предел ожидания.
#[derive(Default)]
pub struct Interrupt;

impl Interrupt {
    pub fn fire(&self) {}
}

pub struct Reader(Global<JObject<'static>>);

fn broken(error: jni::errors::Error) -> io::Error {
    io::Error::other(error.to_string())
}

impl Reader {
    pub fn open(moving: &Moving, at: u64, _: &Interrupt) -> io::Result<Self> {
        let (address, headers, looped) = match moving {
            Moving::Clip(clip) => {
                (clip.url.clone(), clip.headers.iter().map(|(k, v)| format!("{k}\n{v}\n")).collect::<String>(), false)
            }
            Moving::Cover { file, .. } => (file.display().to_string(), String::new(), true),
        };
        let (vm, class) = bridge().map_err(broken)?;
        vm.attach_current_thread(|env| {
            let (address, headers) = (env.new_string(address)?, env.new_string(headers)?);
            let film = env
                .call_static_method(
                    class,
                    jni_str!("filmOpen"),
                    jni_sig!("(Ljava/lang/String;Ljava/lang/String;ZJ)Ljava/lang/Object;"),
                    &[JValue::Object(&address), JValue::Object(&headers), JValue::Bool(looped), JValue::Long(at as jlong)],
                )?
                .l()?;
            env.new_global_ref(film).map(Self)
        })
        .map_err(broken)
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        if let Ok((vm, class)) = bridge() {
            let _ = vm.attach_current_thread(|env| {
                env.call_static_method(class, jni_str!("filmClose"), jni_sig!("(Ljava/lang/Object;)V"), &[JValue::Object(&self.0)])?.v()
            });
        }
    }
}

impl Frames for Reader {
    fn next(&mut self, from: u64) -> io::Result<Option<(u64, Frame)>> {
        let (vm, class) = bridge().map_err(broken)?;
        // Java заполнит кадр через `onPicture`, пока идёт этот вызов.
        let mut frame: Option<Frame> = None;
        let place = std::ptr::from_mut(&mut frame) as jlong;
        let at = vm
            .attach_current_thread(|env| {
                let args = [JValue::Object(&self.0), JValue::Long(from as jlong), JValue::Long(place)];
                env.call_static_method(class, jni_str!("filmNext"), jni_sig!("(Ljava/lang/Object;JJ)J"), &args)?.j()
            })
            .map_err(broken)?;
        if at < 0 {
            return Ok(None);
        }
        frame.map(|f| Some((at as u64, f))).ok_or_else(|| io::Error::other("кадр не разобрался"))
    }
}

/// Плоскости кадра. `place` — адрес из `next`, он жив до конца этого вызова.
#[unsafe(no_mangle)]
extern "system" fn Java_com_radetski_kamerton_Bridge_onPicture<'a>(
    mut env: EnvUnowned<'a>,
    _class: JClass<'a>,
    place: jlong,
    y: JByteBuffer<'a>,
    u: JByteBuffer<'a>,
    v: JByteBuffer<'a>,
    y_row: jint,
    c_row: jint,
    c_step: jint,
    width: jint,
    height: jint,
) {
    let _ = env
        .with_env(|env| -> jni::errors::Result<()> {
            let plane = |buffer: &JByteBuffer, row: jint, step: jint| -> jni::errors::Result<Plane<'_>> {
                let (address, length) = (env.get_direct_buffer_address(buffer)?, env.get_direct_buffer_capacity(buffer)?);
                // Буферы принадлежат кадру, который Java держит открытым до возврата.
                let bytes = unsafe { std::slice::from_raw_parts(address, length) };
                Ok(Plane { bytes, row: row.max(0) as usize, step: step.max(0) as usize })
            };
            let (y, u, v) = (plane(&y, y_row, 1)?, plane(&u, c_row, c_step)?, plane(&v, c_row, c_step)?);
            let mut frame = Frame::new(width.max(0) as u32, height.max(0) as u32);
            if to_rgba(&y, &u, &v, width.max(0) as usize, height.max(0) as usize, frame.make_mut_bytes()) {
                unsafe { *(place as *mut Option<Frame>) = Some(frame) };
            }
            Ok(())
        })
        .into_outcome();
}
