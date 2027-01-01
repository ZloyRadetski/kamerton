//! Движение частиц — формулы из демо, один в один. Координаты считаются от левого
//! верхнего угла слова: `w` — его ширина, `u` — кегль, высота рамки 1,35 кегля.

mod scenes;

use super::art::{Art, Rgb};
use kamerton_core::effects::Motion;
use std::f32::consts::{PI, TAU};

/// Сколько живёт эффект, секунды.
pub const LIFE: f32 = kamerton_core::effects::EFFECT_MS as f32 / 1000.0;

/// Частица: середина, размер, поворот в радианах.
#[derive(Debug, Clone, Copy)]
pub struct Particle {
    pub art: Art,
    pub color: Rgb,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub angle: f32,
    pub alpha: f32,
    pub flip: bool,
    pub mirror: bool,
}

/// Волна под словом: заливка с затуханием вниз и светлый гребень.
#[derive(Debug, Clone)]
pub struct Wave {
    pub fill: String,
    pub crest: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub color: Rgb,
    pub crest_color: Rgb,
    pub fill_alpha: f32,
    pub crest_alpha: f32,
    pub crest_width: f32,
}

/// Слой за текстом или поверх него.
#[derive(Default)]
pub struct Layer {
    pub particles: Vec<Particle>,
    pub waves: Vec<Wave>,
}

#[derive(Default)]
pub struct Frame {
    pub back: Layer,
    pub front: Layer,
}

fn rnd(i: usize, s: usize) -> f32 {
    // В двойной точности, чтобы разброс совпадал с демо.
    let x = (i as f64 * 127.1 + s as f64 * 311.7).sin() * 43758.5453;
    (x - x.floor()) as f32
}

fn unit(v: f32) -> f32 {
    v.clamp(0.0, 1.0)
}

fn out(x: f32) -> f32 {
    1.0 - (1.0 - unit(x)).powi(3)
}

/// Вылет с небольшим перелётом.
fn back(x: f32) -> f32 {
    let x = unit(x) - 1.0;
    1.0 + 2.7 * x * x * x + 1.7 * x * x
}

fn bell(x: f32) -> f32 {
    (unit(x) * PI).sin()
}

/// Путь при начальной скорости `v` с торможением `k`.
fn drag(v: f32, t: f32, k: f32) -> f32 {
    v * (1.0 - (-k * t).exp()) / k
}

struct Draw<'a> {
    colors: &'a [Rgb],
    frame: Frame,
}

impl Draw<'_> {
    fn col(&self, i: usize) -> Rgb {
        self.colors[i % self.colors.len()]
    }

    fn layer(&mut self, front: bool) -> &mut Layer {
        if front { &mut self.frame.front } else { &mut self.frame.back }
    }

    #[allow(clippy::too_many_arguments)]
    fn put(&mut self, front: bool, art: Art, color: Rgb, x: f32, y: f32, s: f32, angle: f32, alpha: f32, sx: f32, sy: f32) {
        if alpha <= 0.01 || s <= 0.3 {
            return;
        }
        let (w, h, alpha) = (s * sx.abs(), s * sy.abs(), unit(alpha));
        let particle = Particle { art, color, x, y, w, h, angle, alpha, flip: sy < 0.0, mirror: sx < 0.0 };
        self.layer(front).particles.push(particle);
    }

    /// Частица без искажения.
    #[allow(clippy::too_many_arguments)]
    fn dot(&mut self, front: bool, art: Art, color: Rgb, x: f32, y: f32, s: f32, angle: f32, alpha: f32) {
        self.put(front, art, color, x, y, s, angle, alpha, 1.0, 1.0);
    }

    #[allow(clippy::too_many_arguments)]
    fn glow(&mut self, front: bool, color: Rgb, x: f32, y: f32, w: f32, h: f32, alpha: f32) {
        self.put(front, Art::Glow, color, x, y, 1.0, 0.0, alpha, w, h);
    }
}

/// Кадр эффекта через `t` секунд после начала.
pub fn frame(motion: Motion, colors: &[Rgb], t: f32, w: f32, u: f32) -> Frame {
    let mut d = Draw { colors, frame: Frame::default() };
    if !(0.0..=LIFE).contains(&t) || colors.is_empty() {
        return d.frame;
    }
    let h = u * 1.35;
    let (cx, mid, top, base) = (w / 2.0, h / 2.0, h * 0.18, h * 0.85);
    let life = unit(t / 0.18) * unit((LIFE - t) / 0.6);
    // Эти рисуют свой свет сами или обходятся без него.
    let own_light = matches!(motion, Motion::Night | Motion::Rays | Motion::Wave | Motion::Stamps | Motion::Lashes | Motion::Lightning)
        || matches!(motion, Motion::Clouds | Motion::Wings | Motion::Shatter | Motion::Clock | Motion::Wisps | Motion::Crown);
    if !own_light {
        let color = d.col(0);
        d.glow(false, color, cx, mid, w + u * 2.6, u * 3.0, life * 0.55);
    }

    match motion {
        Motion::Burst => {
            for i in 0..24 {
                let a = t - rnd(i, 1) * 0.5;
                if a < 0.0 {
                    continue;
                }
                let z = rnd(i, 2);
                let q = a / (1.1 + rnd(i, 3) * 0.8);
                if q >= 1.0 {
                    continue;
                }
                let x = w * ((i % 8) as f32 + rnd(i, 4)) / 8.0
                    + drag(((i % 8) as f32 - 3.5) * u * 3.2 + (rnd(i, 5) - 0.5) * u * 5.0, a, 2.6)
                    + (a * 4.0 + i as f32).sin() * u * 0.25 * q;
                let y = top + drag(-(u * 1.2 + ((i * 5) % 24) as f32 / 24.0 * u * 8.0), a, 2.4) - a * a * u * 0.4;
                let s = u * (0.35 + z * z) * back(a / 0.28) * (1.0 - 0.35 * q * q);
                let angle = (rnd(i, 7) - 0.5) * 0.9 + (a * 3.0 + i as f32).sin() * 0.15;
                let color = d.col(i);
                d.dot(true, Art::Heart, color, x, y, s, angle, (1.0 - q * q * q) * (0.55 + z * 0.45));
            }
        }
        Motion::Beat => {
            let beat = bell(t / 0.28) + 0.8 * bell((t - 0.34) / 0.28) + 0.5 * bell((t - 1.05) / 0.28) + 0.4 * bell((t - 1.39) / 0.28);
            let (first, second) = (d.col(0), d.col(1));
            d.dot(false, Art::Heart, first, cx, mid - u * 0.05, u * 3.1 * back(t / 0.3) * (1.0 + 0.2 * beat), 0.0, life * 0.42);
            for delay in [0.0, 0.34, 1.05, 1.39] {
                let q = (t - delay) / 0.8;
                if q > 0.0 && q < 1.0 {
                    d.dot(false, Art::Outline, second, cx, mid, u * (2.6 + out(q) * 5.0), 0.0, (1.0 - q) * (1.0 - q));
                }
            }
            for i in 0..10 {
                let a = t - if i < 5 { 0.0 } else { 0.34 };
                let q = a / 1.2;
                if q <= 0.0 || q >= 1.0 {
                    continue;
                }
                let an = -PI * (0.08 + rnd(i, 1) * 0.84);
                let speed = u * (6.0 + rnd(i, 2) * 5.0);
                let color = d.col(i);
                d.dot(
                    true,
                    Art::Heart,
                    color,
                    cx + an.cos() * (w * 0.4 + drag(speed, a, 3.5)),
                    mid + an.sin() * (u * 0.4 + drag(speed, a, 3.5)),
                    u * (0.25 + rnd(i, 3) * 0.3) * back(a / 0.2),
                    rnd(i, 4) - 0.5,
                    1.0 - q * q,
                );
            }
        }
        Motion::Flames => {
            for i in 0..13 {
                let x = (i as f32 + 0.5) / 13.0 * w + (rnd(i, 1) - 0.5) * u * 0.2;
                let f = (t * (11.0 + rnd(i, 2) * 7.0) + i as f32 * 2.0).sin();
                let tall = u * (0.9 + rnd(i, 3) * 1.1) * back(unit((t - rnd(i, 4) * 0.25) / 0.35)) * unit((LIFE - t) / 0.7);
                let color = d.col(i);
                d.put(
                    false,
                    Art::Flame,
                    color,
                    x + f * u * 0.05,
                    top + u * 0.22 - tall * (0.5 + 0.07 * f),
                    tall,
                    f * 0.07,
                    0.92 * life,
                    0.8 - 0.1 * f,
                    1.0 + 0.14 * f,
                );
            }
            for i in 0..24 {
                let a = t - rnd(i, 5) * 1.1;
                if a < 0.0 {
                    continue;
                }
                let q = a / (0.8 + rnd(i, 6) * 0.6);
                if q >= 1.0 {
                    continue;
                }
                let color = d.col(i);
                d.dot(
                    true,
                    Art::Ember,
                    color,
                    rnd(i, 7) * w + (a * 5.0 + i as f32).sin() * u * 0.35 * q,
                    top - u * 0.3 - a * u * (1.6 + rnd(i, 8) * 2.0),
                    u * (0.14 + rnd(i, 9) * 0.26) * (1.0 - q * 0.6),
                    0.0,
                    1.0 - q * q,
                );
            }
        }
        Motion::Night => {
            let (first, second) = (d.col(0), d.col(1));
            d.glow(false, first, cx, mid, w + u * 5.0, u * 4.4, life * 0.5);
            let r = out(t / 1.1);
            let (mx, my) = (w + u * 0.15, top + u * 0.2 - r * u * 1.25);
            d.glow(false, second, mx, my, u * 3.0, u * 3.0, life * 0.7);
            d.dot(false, Art::Moon, first, mx, my, u * 1.35 * back(t / 0.4), -0.5 + r * 0.35, life);
            for i in 0..16 {
                let q = t - rnd(i, 1) * 1.3;
                if q <= 0.0 || q >= 1.0 {
                    continue;
                }
                let x = -u * 1.5 + rnd(i, 2) * (w + u * 3.0);
                let y = -u * 1.7 + rnd(i, 3) * u * 1.9;
                let s = u * (0.22 + rnd(i, 4).powi(2) * 0.6) * bell(q);
                let color = d.col(i);
                d.glow(true, first, x, y, s * 2.2, s * 2.2, bell(q) * 0.6);
                d.dot(true, Art::Star, color, x, y, s, q * 0.8, bell(q));
            }
            let q = (t - 0.55) / 0.75;
            if q > 0.0 && q < 1.0 {
                d.dot(
                    true,
                    Art::Comet,
                    second,
                    -u * 2.0 + out(q) * (w + u * 2.5),
                    -u * 2.0 + out(q) * u * 1.3,
                    u * 3.0 * bell(q * 0.8 + 0.1),
                    0.22,
                    bell(q),
                );
            }
        }
        Motion::Sparkle => {
            for i in 0..18 {
                let big = i < 4;
                let delay = if big { i as f32 * 0.22 } else { rnd(i, 1) * 1.5 };
                let q = (t - delay) / if big { 0.9 } else { 0.7 };
                if q <= 0.0 || q >= 1.0 {
                    continue;
                }
                let along = if big { [0.08, 0.92, 0.42, 0.7][i] } else { rnd(i, 2) };
                let x = -u * 0.6 + along * (w + u * 1.2);
                let y = if big { [0.0, u * 0.2, -u, h][i] } else { -u * 1.4 + rnd(i, 3) * (h + u * 1.9) };
                let size = if big { 1.5 } else { 0.25 + rnd(i, 4) * 0.5 };
                let s = u * size * back(q / 0.35) * (1.0 - unit((q - 0.5) * 2.0));
                let (first, color) = (d.col(0), d.col(i));
                d.glow(true, first, x, y, s * 1.7, s * 1.7, bell(q) * 0.75);
                d.dot(true, Art::Star, color, x, y, s, q * 1.1, 1.0);
            }
        }
        Motion::Rain => {
            for i in 0..46 {
                let near = i % 2 == 0;
                let dur = if near { 0.48 } else { 0.66 };
                let q = (t - rnd(i, 1) * 1.45) / dur;
                if q <= 0.0 {
                    continue;
                }
                let x0 = -u * 1.1 + rnd(i, 2) * (w + u * 2.6);
                let y0 = -u * 3.0;
                let y1 = if near { top + u * 0.12 } else { base + u * 0.5 };
                if q < 1.0 {
                    let y = y0 + q * q * 0.5 * (y1 - y0) + q * 0.5 * (y1 - y0);
                    let color = d.col(i);
                    let (len, alpha, thick) = if near { (1.7, 1.0, 1.5) } else { (1.1, 0.55, 1.2) };
                    d.put(near, Art::Streak, color, x0 - q * u * 0.7, y, u * len, 0.24, unit(q * 4.0) * alpha, thick, 1.0);
                } else if near {
                    let s = (q - 1.0) * dur;
                    if s > 0.32 {
                        continue;
                    }
                    for k in 0..3 {
                        let vx = (k as f32 - 1.0) * u * 2.2 + (rnd(i + k, 3) - 0.5) * u;
                        let vy = -u * (2.4 + rnd(i + k, 4) * 1.6);
                        let color = d.col(1);
                        d.dot(true, Art::Drop, color, x0 - u * 0.7 + vx * s, y1 + vy * s + u * 13.0 * s * s, u * 0.16, 0.0, 1.0 - s / 0.32);
                    }
                }
            }
        }
        Motion::Snow => {
            for i in 0..34 {
                let z = rnd(i, 1);
                let a = t - rnd(i, 2) * 1.1;
                if a < 0.0 {
                    continue;
                }
                let lands = i % 5 == 0;
                let mut y = -u * 2.1 + a * u * (1.1 + z * 1.6);
                let x = -u * 1.2 + rnd(i, 3) * (w + u * 2.4) + (a * 2.2 + i as f32).sin() * u * 0.45 * z;
                let mut angle = a * (rnd(i, 4) - 0.5) * 3.0;
                let mut alpha = unit(a * 4.0) * unit((LIFE - t) / 0.5) * (0.35 + z * 0.65);
                if lands && x > 0.0 && x < w && y > top {
                    y = top;
                    angle = 0.0;
                } else {
                    alpha *= unit((h + u * 1.1 - y) / u);
                }
                let color = d.col(i);
                d.dot(z > 0.45, Art::Flake, color, x, y, u * (0.3 + z * z * 0.65), angle, alpha);
            }
        }
        Motion::Drip => {
            const FORM: f32 = 0.38;
            const FALL: f32 = 0.62;
            for i in 0..3 {
                let a = t - i as f32 * 0.42;
                if a < 0.0 {
                    continue;
                }
                let x = w * [0.24, 0.74, 0.52][i];
                let (y0, y1) = (base - u * 0.05, base + u * 2.1);
                let (first, second) = (d.col(0), d.col(1));
                if a < FORM {
                    d.dot(true, Art::Drop, first, x, y0 + u * 0.18 * out(a / FORM), u * 0.62 * back(a / FORM), 0.0, 1.0);
                } else if a < FORM + FALL {
                    let q = (a - FORM) / FALL;
                    let y = y0 + u * 0.18 + (y1 - y0) * q * q;
                    d.put(true, Art::Drop, first, x, y, u * 0.62, 0.0, 1.0, 1.0 - 0.22 * q, 1.0 + 0.4 * q);
                } else {
                    let s = a - FORM - FALL;
                    if s > 0.5 {
                        continue;
                    }
                    let q = s / 0.5;
                    // Круг по воде: рамка картинки чуть шире эллипса демо.
                    let (rx, ry) = (u * (0.2 + out(q) * 0.9), u * (0.06 + out(q) * 0.25));
                    d.put(true, Art::Ripple, second, x, y1 + u * 0.3, 1.0, 0.0, (1.0 - q) * 0.9, rx * 2.0 / 0.92, ry * 2.0 / 0.92);
                    for k in 0..5 {
                        let vx = (k as f32 - 2.0) * u * 1.5;
                        let vy = -u * (2.6 + rnd(k, i) * 1.8);
                        let color = d.col(k);
                        d.dot(
                            true,
                            Art::Drop,
                            color,
                            x + vx * s,
                            y1 + u * 0.2 + vy * s + u * 11.0 * s * s,
                            u * 0.2 * (1.0 - q * 0.5),
                            0.0,
                            1.0 - q,
                        );
                    }
                }
            }
        }
        Motion::Rays => {
            let a = bell(t / LIFE * 0.9 + 0.05);
            let rise = out(t);
            let first = d.col(0);
            d.glow(false, first, cx, mid + u * (0.6 - rise * 0.7), w + u * 5.0, u * 4.6, a * 0.75);
            for k in 0..18 {
                let an = k as f32 * TAU / 18.0 + t * 0.28;
                let third = (k % 3) as f32;
                let len = u * (1.5 + third * 0.5 + 0.25 * (t * 5.0 + k as f32).sin()) * out((t - third * 0.08) / 0.7);
                let r = u * 0.7 + len / 2.0;
                let color = d.col(k);
                d.dot(
                    false,
                    Art::Ray,
                    color,
                    cx + an.cos() * (w * 0.38 + r),
                    mid + an.sin() * (u * 0.2 + r * 0.8),
                    len,
                    an + PI / 2.0,
                    a * 0.9,
                );
            }
            for i in 0..12 {
                let q = (t - rnd(i, 1)) / 1.2;
                if q <= 0.0 || q >= 1.0 {
                    continue;
                }
                let color = d.col(i);
                d.dot(
                    true,
                    Art::Ember,
                    color,
                    -u + rnd(i, 2) * (w + u * 2.0),
                    u * 0.4 - q * u * 1.4 - rnd(i, 3) * u,
                    u * (0.15 + rnd(i, 4) * 0.3),
                    0.0,
                    bell(q),
                );
            }
        }
        Motion::Flutter => {
            for i in 0..22 {
                let coin = i % 3 == 2;
                let z = rnd(i, 1);
                let a = t - rnd(i, 2) * 0.55;
                if a < 0.0 {
                    continue;
                }
                let x = rnd(i, 3) * w
                    + drag(((i % 7) as f32 - 3.0) * u * 3.4 + (rnd(i, 4) - 0.5) * u * 4.0, a, 2.0)
                    + if coin { 0.0 } else { (a * 4.0 + i as f32).sin() * u * 0.4 };
                let y = top + drag(-u * (3.0 + ((i * 7) % 22) as f32 / 22.0 * 9.0), a, 2.2) + a * a * u * if coin { 2.6 } else { 1.5 };
                let alpha = unit((LIFE - 0.2 - a) / 0.6) * (0.5 + z * 0.5);
                let flip = (a * if coin { 11.0 } else { 6.0 } + i as f32).cos();
                let size = if coin { 0.45 + z * 0.25 } else { 0.75 + z * 0.6 };
                let angle = if coin { 0.0 } else { (a * 3.0 + i as f32 * 2.0).sin() * 0.55 };
                let color = d.col(i);
                let art = if coin { Art::Coin } else { Art::Bill };
                d.put(z > 0.4, art, color, x, y, u * size * back(a / 0.22), angle, alpha, flip.abs().max(0.12), 1.0);
            }
        }
        Motion::Flyby => {
            for i in 0..14 {
                let a = t - rnd(i, 1) * 0.4;
                if a < 0.0 {
                    continue;
                }
                let z = rnd(i, 2);
                let q = a / (1.5 + rnd(i, 3) * 0.5);
                if q >= 1.0 {
                    continue;
                }
                let swing = (a * 4.5 + i as f32 * 2.0).sin();
                let x = rnd(i, 4) * w + drag(((i % 7) as f32 - 2.4) * u * 2.6 + (rnd(i, 5) - 0.5) * u * 3.0, a, 1.6) + swing * u * 0.45;
                let y =
                    top + u * 0.4 - rnd(i, 7) * u * 0.9 + drag(-u * (0.8 + ((i * 5) % 14) as f32 / 14.0 * 7.0), a, 2.2) + a * a * u * 0.55;
                let color = d.col(i);
                d.dot(
                    true,
                    Art::Feather,
                    color,
                    x,
                    y,
                    u * (0.45 + z * 0.75) * back(a / 0.25),
                    -0.6 + swing * 0.55,
                    (1.0 - q * q) * (0.6 + z * 0.4),
                );
            }
            for i in 0..5 {
                let a = t - 0.15 - i as f32 * 0.12;
                let q = a / 1.7;
                if q <= 0.0 || q >= 1.0 {
                    continue;
                }
                let flap = (a * 15.0 + i as f32 * 2.0).sin();
                let color = d.col(i + 1);
                d.put(
                    true,
                    Art::Bird,
                    color,
                    w * 0.6 + out(q) * u * (4.0 + i as f32 * 0.9),
                    top - out(q) * u * (2.0 + i as f32 * 0.35) + (a * 6.0 + i as f32).sin() * u * 0.12,
                    u * (0.9 - q * 0.45),
                    -0.15,
                    unit(a * 6.0) * (1.0 - q * q),
                    1.0,
                    0.35 + 0.65 * flap,
                );
            }
        }
        Motion::Bubbles => {
            for i in 0..18 {
                let z = rnd(i, 1);
                let front = z > 0.4;
                let a = t + 0.25 - i as f32 * 0.075;
                if a < 0.0 {
                    continue;
                }
                let dur = 0.9 + rnd(i, 3) * 0.8;
                let q = a / dur;
                let x = -u * 1.4 + (((i * 7) % 18) as f32 + rnd(i, 4)) / 18.0 * (w + u * 2.8) + (a * 3.0 + i as f32).sin() * u * 0.35;
                let y = top + u * 0.1 - a * u * (1.3 + rnd(i, 6) * 2.2);
                let s = u * (0.28 + z * z * 0.95);
                let color = d.col(i);
                if q < 1.0 {
                    let wobble = 0.07 * (a * 9.0 + i as f32).sin();
                    let angle = (a * 2.0 + i as f32).sin() * 0.2;
                    d.put(front, Art::Bubble, color, x, y, s * back(a / 0.35), angle, 0.95, 1.0 + wobble, 1.0 - wobble);
                } else {
                    let p = (a - dur) / 0.22;
                    if p < 1.0 {
                        d.dot(front, Art::Star, color, x, y, s * (0.6 + out(p) * 0.8), p, 1.0 - p);
                    }
                }
            }
        }
        Motion::Wave => {
            let a = bell(t / LIFE * 0.85 + 0.08);
            let rise = out(t / 0.8);
            let (x0, x1) = (-u * 1.8, w + u * 1.8);
            let first = d.col(0);
            d.glow(false, first, cx, base, w + u * 4.0, u * 2.4, a * 0.6);
            for k in 0..3 {
                let front = k == 2;
                let level = base + u * (0.62 - rise * 0.55) + k as f32 * u * 0.2;
                let points: Vec<(f32, f32)> = (0..=40)
                    .map(|j| {
                        let p = j as f32 / 40.0;
                        let x = x0 + p * (x1 - x0);
                        let ripple =
                            0.28 * (x / u * 2.3 - t * (5.0 + k as f32) + k as f32 * 2.0).sin() + 0.14 * (x / u * 4.1 - t * 8.0).sin();
                        (x, level - bell(p) * u * ripple)
                    })
                    .collect();
                let path = |points: &[(f32, f32)]| {
                    let mut out = String::with_capacity(points.len() * 14);
                    for (j, (x, y)) in points.iter().enumerate() {
                        let op = if j == 0 { 'M' } else { 'L' };
                        out.push_str(&format!("{op}{x:.1} {y:.1}"));
                    }
                    out
                };
                let mut fill = path(&points);
                fill.push_str(&format!("Q{:.1} {:.1} {:.1} {:.1}Z", cx, level + u * 1.7, x0, level));
                let wave = Wave {
                    fill,
                    crest: path(&points[4..37]),
                    x: x0,
                    y: level - u * 0.5,
                    w: x1 - x0,
                    h: u * 1.8,
                    color: d.col(k),
                    crest_color: d.col(2),
                    fill_alpha: a * if front { 0.8 } else { 0.6 },
                    crest_alpha: a * 0.85,
                    crest_width: u * 0.05,
                };
                d.layer(front).waves.push(wave);
            }
            for i in 0..18 {
                let s = t - rnd(i, 1) * 1.4;
                let q = s / 0.7;
                if q <= 0.0 || q >= 1.0 {
                    continue;
                }
                let color = d.col(2);
                d.dot(
                    true,
                    Art::Bubble,
                    color,
                    -u + rnd(i, 2) * (w + u * 2.0) + s * u * 1.2,
                    base + u * 0.25 - u * (2.6 * s - 3.4 * s * s) * (0.5 + rnd(i, 3)),
                    u * (0.12 + rnd(i, 4) * 0.22),
                    0.0,
                    1.0 - q * q,
                );
            }
        }
        Motion::Notes => {
            for i in 0..16 {
                let a = t - i as f32 * 0.07;
                if a < 0.0 {
                    continue;
                }
                let q = a / 1.4;
                if q >= 1.0 {
                    continue;
                }
                let side = if i % 2 == 1 { 1.0 } else { -1.0 };
                let x = cx + side * (rnd(i, 1) * w * 0.4 + out(q) * u * (1.0 + rnd(i, 2) * 2.2));
                let y = top - out(q) * u * (1.4 + rnd(i, 3) * 1.2) + (a * 8.0 + i as f32).sin() * u * 0.28;
                let s = u * (0.5 + rnd(i, 4) * 0.5) * back(a / 0.22) * (1.0 - 0.3 * q);
                let color = d.col(i);
                d.glow(true, color, x, y, s * 2.0, s * 2.0, (1.0 - q) * 0.45);
                let art = if i % 3 != 0 { Art::Note1 } else { Art::Note2 };
                d.dot(true, art, color, x, y, s, (a * 7.0 + i as f32).sin() * 0.3, 1.0 - q * q * q);
            }
        }
        Motion::Stamps => scenes::stamps(&mut d, t, w, u),
        Motion::Lashes => scenes::lashes(&mut d, t, w, u),
        Motion::Blooms => scenes::blooms(&mut d, t, w, u),
        Motion::Gusts => scenes::gusts(&mut d, t, w, u),
        Motion::Lightning => scenes::lightning(&mut d, t, w, u),
        Motion::Clouds => scenes::clouds(&mut d, t, w, u),
        Motion::Wings => scenes::wings(&mut d, t, w, u),
        Motion::Shatter => scenes::shatter(&mut d, t, w, u),
        Motion::Clock => scenes::clock(&mut d, t, w, u),
        Motion::Confetti => scenes::confetti(&mut d, t, w, u),
        Motion::Wisps => scenes::wisps(&mut d, t, w, u),
        Motion::Crown => scenes::crown(&mut d, t, w, u),
    }
    d.frame
}

#[cfg(test)]
mod tests {
    use super::*;
    use kamerton_core::effects::Matcher;

    #[test]
    fn every_effect_draws_and_then_ends() {
        let matcher = Matcher::builtin();
        for effect in matcher.effects() {
            let mut most = 0;
            for step in 0..=24 {
                let f = frame(effect.motion, &effect.colors, step as f32 * 0.1, 90.0, 24.0);
                let all = || f.back.particles.iter().chain(&f.front.particles);
                most = most.max(all().count());
                assert!(all().all(|p| p.x.is_finite() && p.y.is_finite() && p.w >= 0.0 && p.h >= 0.0), "{}", effect.id);
            }
            assert!(most > 0, "{} ничего не рисует", effect.id);
            assert!(most <= 64, "{}: слишком много частиц, {most}", effect.id);
            assert!(frame(effect.motion, &effect.colors, LIFE + 0.01, 90.0, 24.0).front.particles.is_empty());
        }
    }
}
