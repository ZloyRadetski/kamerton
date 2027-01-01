//! Вторая партия эффектов: формулы из демо, один в один. Рамка слова — `w` на 1,35 кегля.

use super::{Art, Draw, LIFE, back, bell, drag, out, rnd, unit};
use std::f32::consts::{PI, TAU};

/// Цвета, не зависящие от эффекта.
const LEAF: [u8; 3] = [0x4f, 0xa8, 0x61];
const LASH: [u8; 3] = [0xd5, 0xef, 0xff];
const GUST: [u8; 3] = [0xcf, 0xe6, 0xff];
const STORM_CLOUD: [u8; 3] = [0x49, 0x50, 0x6e];
const FEATHER: [u8; 3] = [0xb9, 0xc8, 0xf5];
const WHITE: [u8; 3] = [0xff, 0xff, 0xff];

/// Появление и уход эффекта целиком.
fn life(t: f32) -> f32 {
    unit(t / 0.18) * unit((LIFE - t) / 0.6)
}

/// Отпечатки помады вокруг слова.
pub(super) fn stamps(d: &mut Draw, t: f32, w: f32, u: f32) {
    let h = u * 1.35;
    // Место: доля ширины слова, высота от его середины в кеглях, размер, наклон.
    const PRINTS: [[f32; 4]; 5] =
        [[0.0, -1.3, 1.9, -0.35], [0.9, -1.45, 1.6, 0.3], [0.45, -2.45, 1.35, -0.08], [-0.35, -2.5, 1.15, 0.28], [1.3, -2.55, 1.5, -0.22]];
    for (i, [px, py, size, rot]) in PRINTS.into_iter().enumerate() {
        let a = t - i as f32 * 0.24;
        if a < 0.0 {
            continue;
        }
        let (x, y) = (w * px, h * 0.5 + py * u);
        let color = d.col(i);
        d.glow(false, color, x, y, u * size * 1.9, u * size * 1.5, bell(a / 0.5) * 0.6);
        let scale = 1.0 + 0.9 * (1.0 - out(a / 0.16));
        d.dot(true, Art::Lips, color, x, y, u * size * scale, rot, unit(a / 0.07) * unit((LIFE - t) / 0.7));
        for k in 0..3 {
            let q = a / 0.8;
            if q >= 1.0 {
                break;
            }
            let an = -PI * (0.2 + k as f32 * 0.3) + (rnd(i, k) - 0.5) * 0.4;
            let far = drag(u * 7.0, a, 3.0);
            let heart = d.col(1);
            let angle = (k as f32 - 1.0) * 0.4;
            d.dot(
                true,
                Art::Heart,
                heart,
                x + an.cos() * far,
                y + an.sin() * far - a * u * 0.6,
                u * 0.5 * back(a / 0.2),
                angle,
                1.0 - q * q,
            );
        }
    }
}

/// Закрытые глаза с длинными ресницами дважды взмахивают.
pub(super) fn lashes(d: &mut Draw, t: f32, w: f32, u: f32) {
    let cx = w / 2.0;
    let grow = back(t / 0.34);
    let flap = bell((t - 0.75) / 0.24) + bell((t - 1.08) / 0.24);
    let y = -u * 0.7;
    let first = d.col(0);
    d.glow(false, first, cx, y, u * 6.0, u * 2.6, life(t) * 0.4);
    for side in [-1.0, 1.0] {
        let size = u * 2.1 * (0.6 + 0.4 * grow);
        d.put(true, Art::Lash, LASH, cx + side * u * 1.25, y - flap * u * 0.14, size, side * -0.07, life(t), 1.0, 1.0 - 0.55 * flap);
    }
    for i in 0..7 {
        let q = (t - 0.2 - rnd(i, 1) * 1.3) / 0.7;
        if q <= 0.0 || q >= 1.0 {
            continue;
        }
        let side = if i % 2 == 1 { 1.0 } else { -1.0 };
        let x = cx + side * u * (1.7 + rnd(i, 2) * 1.3) + (rnd(i, 5) - 0.5) * u * 0.4;
        let color = d.col(i);
        d.dot(true, Art::Star, color, x, y - u * (0.9 - rnd(i, 3) * 1.2), u * (0.35 + rnd(i, 4) * 0.45) * bell(q), q, bell(q));
    }
}

/// Цветы распускаются вокруг слова, потом осыпаются лепестки.
pub(super) fn blooms(d: &mut Draw, t: f32, w: f32, u: f32) {
    let h = u * 1.35;
    let base = h * 0.85;
    for i in 0..9 {
        let up = i % 2 == 0;
        let x = -u * 0.9 + (i as f32 / 8.0) * (w + u * 1.8) + (rnd(i, 1) - 0.5) * u * 0.3;
        let y = if up { -u * 0.5 - rnd(i, 2) * u * 0.5 } else { base + u * 0.65 + rnd(i, 2) * u * 0.4 };
        let a = t - rnd(i, 3) * 0.4;
        if a < 0.0 {
            continue;
        }
        let s = u * (0.85 + rnd(i, 4) * 0.8);
        let g = back(a / 0.5) * unit((LIFE - t) / 0.5);
        let leaf_x = x + ((i % 3) as f32 - 1.0) * s * 0.35;
        let leaf_y = y + if up { s * 0.22 } else { -s * 0.1 };
        let turn = if up { -0.4 } else { 2.2 } + (rnd(i, 5) - 0.5);
        d.dot(false, Art::Leaf, LEAF, leaf_x, leaf_y, s * 0.75 * g, turn, 0.9 * life(t));
        let color = d.col(i);
        d.dot(false, Art::Bloom, color, x, y, s * g, (rnd(i, 6) - 0.5) * 1.2 - 1.4 * (1.0 - out(a / 0.7)), life(t));
    }
    for i in 0..20 {
        let a = t - 0.55 - rnd(i, 1) * 0.9;
        if a < 0.0 {
            continue;
        }
        let q = a / 1.1;
        if q >= 1.0 {
            continue;
        }
        let x = rnd(i, 2) * w + (a * 4.0 + i as f32).sin() * u * 0.55 + (rnd(i, 3) - 0.5) * u * 2.0 * a;
        let y = if i % 2 == 1 { h } else { 0.0 } - u * 0.1 + a * u * (0.7 + rnd(i, 4)) + a * a * u * 0.7;
        let color = d.col(i);
        let turn = (a * 5.0 + i as f32).cos().abs().max(0.15);
        d.put(
            true,
            Art::Petal,
            color,
            x,
            y,
            u * (0.45 + rnd(i, 5) * 0.35),
            a * (rnd(i, 6) - 0.5) * 5.0,
            unit(a * 6.0) * (1.0 - q * q),
            turn,
            1.0,
        );
    }
}

/// Порывы ветра сквозь строку уносят листья.
pub(super) fn gusts(d: &mut Draw, t: f32, w: f32, u: f32) {
    for i in 0..8 {
        let front = i % 2 == 1;
        let q = (t - i as f32 * 0.14) / 0.95;
        if q <= 0.0 || q >= 1.0 {
            continue;
        }
        let s = u * (3.4 + rnd(i, 1) * 2.4);
        let x = -u * 2.6 + out(q * 0.9) * (w + u * 4.6);
        let y = -u * 1.1 + ((i * 3) % 8) as f32 / 8.0 * u * 3.2;
        d.dot(front, Art::Gust, GUST, x, y, s, (rnd(i, 2) - 0.5) * 0.12, bell(q) * if front { 0.8 } else { 0.55 });
    }
    for i in 0..22 {
        let z = rnd(i, 3);
        let a = t - rnd(i, 4) * 0.8;
        if a < 0.0 {
            continue;
        }
        let x = -u * 2.8 + drag(u * (11.0 + rnd(i, 5) * 9.0), a, 0.7);
        let y = -u * 0.9 + rnd(i, 6) * u * 2.9 + (a * 5.0 + i as f32).sin() * u * 0.55 - a * a * u * 0.7;
        let alpha = unit(a * 6.0) * unit((w + u * 3.4 - x) / (u * 1.5)) * unit((LIFE - t) / 0.5);
        let color = d.col(i);
        d.put(
            z > 0.4,
            Art::Leaf,
            color,
            x,
            y,
            u * (0.35 + z * 0.5),
            a * (5.0 + rnd(i, 7) * 5.0) + i as f32,
            alpha,
            1.0,
            0.25 + 0.75 * (a * 7.0 + i as f32).cos().abs(),
        );
    }
}

/// Туча над словом и два удара молнии с искрами.
pub(super) fn lightning(d: &mut Draw, t: f32, w: f32, u: f32) {
    let h = u * 1.35;
    let grow = out(t / 0.3);
    for i in 0..5 {
        let x = w * (i as f32 / 4.0) + if i % 2 == 1 { u * 0.3 } else { -u * 0.3 } * grow;
        let y = -u * 2.5 + (i % 2) as f32 * u * 0.35;
        d.dot(false, Art::Cloud, STORM_CLOUD, x, y, u * (2.3 + rnd(i, 1)) * (0.6 + 0.4 * grow), 0.0, 0.9 * life(t));
    }
    // Начало, место по ширине слова и в какую сторону изогнута.
    for (n, [t0, px, dir]) in [[0.05, 0.28, -1.0], [0.8, 0.74, 1.0]].into_iter().enumerate() {
        let a = t - t0;
        if a < 0.0 {
            continue;
        }
        let (x, hit, s) = (w * px, h * 0.2, u * 3.1);
        let color = d.col(n);
        d.glow(false, color, x, hit - u * 0.8, w + u * 4.0, u * 5.0, unit(a / 0.05) * (1.0 - unit(a / 0.6)) * 0.8);
        let reach = out(a / 0.07);
        d.put(true, Art::Bolt, color, x + dir * u * 0.12, hit - s * 0.48 * reach, s, dir * 0.08, 1.0 - unit((a - 0.2) / 0.25), dir, reach);
        for i in 0..12 {
            let q = a / (0.45 + rnd(i, n) * 0.35);
            if q >= 1.0 {
                continue;
            }
            let vx = (rnd(i, n + 2) - 0.5) * u * 11.0;
            let vy = -u * (1.5 + rnd(i, n + 4) * 5.0);
            let size = u * (0.2 + rnd(i, n + 6) * 0.25);
            d.dot(true, Art::Ember, color, x + vx * a, hit + vy * a + u * 12.0 * a * a, size, 0.0, 1.0 - q * q);
        }
    }
}

/// Облака выплывают из-за слова и расходятся.
pub(super) fn clouds(d: &mut Draw, t: f32, w: f32, u: f32) {
    let (cx, mid) = (w / 2.0, u * 1.35 / 2.0);
    let first = d.col(0);
    d.glow(false, first, cx, mid - u * 0.6, w + u * 6.0, u * 4.8, life(t) * 0.55);
    for i in 0..6 {
        let side = if i % 2 == 1 { 1.0 } else { -1.0 };
        let rank = i >> 1;
        let m = out(t / 2.2);
        let x = cx + side * (u * (0.5 + rank as f32 * 1.5) + w * 0.15 + m * u * (0.9 + rank as f32 * 0.8));
        let y = -u * [0.75, 1.85, 0.8][rank] - if side > 0.0 { u * 0.3 } else { 0.0 } + (t * 2.0 + i as f32).sin() * u * 0.08;
        let color = d.col(i);
        let s = u * [2.9, 2.3, 1.8][rank] * back(unit((t - rank as f32 * 0.12) / 0.5));
        d.dot(false, Art::Cloud, color, x, y, s, 0.0, life(t) * 0.62);
    }
    for i in 0..8 {
        let q = (t - 0.3 - rnd(i, 4) * 1.2) / 0.8;
        if q <= 0.0 || q >= 1.0 {
            continue;
        }
        let x = -u + rnd(i, 5) * (w + u * 2.0);
        let y = -u * 2.0 + rnd(i, 6) * u * 1.8;
        d.dot(true, Art::Star, WHITE, x, y, u * (0.25 + rnd(i, 7) * 0.3) * bell(q), q, bell(q) * 0.9);
    }
}

/// За словом расправляются крылья, сверху опускается нимб.
pub(super) fn wings(d: &mut Draw, t: f32, w: f32, u: f32) {
    let (cx, mid) = (w / 2.0, u * 1.35 / 2.0);
    let g = out(t / 0.55);
    let s = u * 3.3 * (0.45 + 0.55 * g);
    let flap = (t * 5.5).sin() * 0.12 * g;
    let (first, second) = (d.col(0), d.col(1));
    d.glow(false, first, cx, 0.0, w + u * 4.0, u * 4.0, life(t) * 0.4);
    for k in 0..3 {
        let side = k as f32 - 1.0;
        let alpha = life(t) * if k == 1 { 0.55 } else { 0.35 };
        d.put(false, Art::Ray, first, cx + side * u * 1.1, -u * 0.9, u * 3.6, PI + side * 0.28, alpha, 2.2, 1.0);
    }
    for (side, art) in [(-1.0, Art::WingL), (1.0, Art::WingR)] {
        d.dot(false, art, second, cx + side * (w * 0.5 + s * 0.22), mid - s * 0.38, s, side * (0.5 * (1.0 - g) - flap), life(t) * 0.9);
    }
    let y = -u * 0.4 - (1.0 - back(t / 0.6)) * u * 1.6 + (t * 3.5).sin() * u * 0.07;
    d.glow(true, first, cx, y, u * 3.6, u * 1.6, life(t) * 0.5);
    d.dot(true, Art::Halo, first, cx, y, u * 2.5, 0.0, unit(t / 0.25) * unit((LIFE - t) / 0.5));
    for i in 0..9 {
        let a = t - 0.3 - rnd(i, 1) * 0.9;
        if a < 0.0 {
            continue;
        }
        let q = a / 1.2;
        if q >= 1.0 {
            continue;
        }
        let x = cx + (rnd(i, 2) - 0.5) * (w + u * 5.0) + (a * 3.0 + i as f32).sin() * u * 0.5;
        let y = -u * 1.2 + rnd(i, 3) * u + a * u * 1.6;
        d.dot(true, Art::Feather, FEATHER, x, y, u * (0.4 + rnd(i, 4) * 0.35), -0.7 + (a * 3.0 + i as f32).sin() * 0.6, bell(q));
    }
}

/// За словом трескается стекло и осыпается осколками.
pub(super) fn shatter(d: &mut Draw, t: f32, w: f32, u: f32) {
    let h = u * 1.35;
    let (cx, mid) = (w / 2.0, h / 2.0);
    let k = 0.65 + 0.35 * out(t / 0.09);
    let (first, third) = (d.col(0), d.col(2));
    d.glow(false, third, cx, mid, w + u * 3.0, u * 3.2, (1.0 - unit(t / 0.7)) * 0.8);
    let alpha = unit(t / 0.04) * unit((1.7 - t) / 0.6) * 0.9;
    d.put(false, Art::Crack, first, cx, mid, 1.0, 0.0, alpha, (w + u * 3.6) * k, u * 4.4 * k);
    for i in 0..26 {
        let a = t - 0.1 - rnd(i, 1) * 0.18;
        if a < 0.0 {
            continue;
        }
        let q = a / (1.0 + rnd(i, 2) * 0.7);
        if q >= 1.0 {
            continue;
        }
        let fx = rnd(i, 3);
        let x = fx * w + drag((fx - 0.5) * u * 9.0 + (rnd(i, 4) - 0.5) * u * 3.0, a, 2.0);
        let y = mid + (rnd(i, 5) - 0.5) * h + drag(-u * (1.0 + rnd(i, 6) * 5.0), a, 2.0) + a * a * u * 4.5;
        let color = d.col(i);
        d.put(
            true,
            Art::Shard,
            color,
            x,
            y,
            u * (0.22 + rnd(i, 7).powi(2) * 0.7),
            a * (rnd(i, 8) - 0.5) * 14.0 + i as f32,
            (1.0 - q * q * q) * 0.95,
            (a * 8.0 + i as f32).cos().abs().max(0.2),
            1.0,
        );
    }
}

/// За словом проступают часы, стрелки разгоняются.
pub(super) fn clock(d: &mut Draw, t: f32, w: f32, u: f32) {
    let (cx, mid) = (w / 2.0, u * 1.35 / 2.0);
    let s = u * 4.4 * back(t / 0.38);
    let minute = t * 1.6 + t * t * t * 2.4;
    let (first, second) = (d.col(0), d.col(1));
    d.glow(false, first, cx, mid, u * 6.0, u * 6.0, life(t) * 0.35);
    d.dot(false, Art::Dial, first, cx, mid, s, -0.25 * (1.0 - out(t / 0.6)), life(t) * 0.6);
    d.dot(false, Art::Hand, second, cx, mid, s * 0.86, minute, life(t) * 0.7);
    d.put(false, Art::Hand, first, cx, mid, s * 0.58, minute / 12.0 + 1.0, life(t) * 0.85, 1.7, 1.0);
    for i in 0..10 {
        let a = t - 0.2 - i as f32 * 0.14;
        if a < 0.0 {
            continue;
        }
        let q = a / 0.9;
        if q >= 1.0 {
            continue;
        }
        let x = rnd(i, 1) * w + (a * 4.0 + i as f32).sin() * u * 0.2;
        let color = d.col(i);
        d.dot(true, Art::Ember, color, x, -u * 0.4 + a * a * u * 3.4, u * (0.16 + rnd(i, 2) * 0.2), 0.0, bell(q));
    }
}

/// Две хлопушки стреляют конфетти и серпантином.
pub(super) fn confetti(d: &mut Draw, t: f32, w: f32, u: f32) {
    let base = u * 1.35 * 0.85;
    // Левая хлопушка и правая.
    for (n, side) in [-1.0f32, 1.0].into_iter().enumerate() {
        let (mx, my) = (if n == 0 { -u * 1.1 } else { w + u * 1.1 }, base + u * 0.7);
        let kick = bell((t - 0.14) / 0.22);
        let color = d.col(n * 4);
        d.put(
            true,
            Art::Cone,
            color,
            mx + side * (u * 0.32 + kick * u * 0.25),
            my + u * 0.38 + kick * u * 0.2,
            u * 1.5 * back(t / 0.18),
            0.0,
            unit((1.5 - t) / 0.4),
            -side,
            1.0,
        );
        // Зерно разброса у сторон своё: 1 и 3.
        let seed = n * 2 + 1;
        for i in 0..22 {
            let z = rnd(i, seed + 1);
            let a = t - 0.14 - rnd(i, seed + 2) * 0.12;
            if a < 0.0 {
                continue;
            }
            let q = a / (1.4 + rnd(i, seed + 3) * 0.8);
            if q >= 1.0 {
                continue;
            }
            let an = -PI / 2.0 - side * (0.1 + rnd(i, seed + 4) * 1.05);
            let speed = u * (9.0 + rnd(i, seed + 5) * 11.0);
            let x = mx + drag(an.cos() * speed, a, 2.6) + (a * 6.0 + i as f32).sin() * u * 0.2;
            let y = my + drag(an.sin() * speed, a, 2.6) + a * a * u * 1.9;
            let ribbon = i % 6 == 0;
            let color = d.col(i + n * 2);
            let turn = if ribbon { 0.8 } else { (a * 9.0 + i as f32).cos().abs().max(0.15) };
            d.put(
                z > 0.35,
                if ribbon { Art::Curl } else { Art::Confetti },
                color,
                x,
                y,
                u * if ribbon { 1.1 } else { 0.28 + z * 0.2 },
                a * (rnd(i, 7) - 0.5) * if ribbon { 3.0 } else { 11.0 } + i as f32,
                1.0 - q * q * q,
                turn,
                1.0,
            );
        }
    }
}

/// Дым поднимается лентами и тает.
pub(super) fn wisps(d: &mut Draw, t: f32, w: f32, u: f32) {
    for i in 0..7 {
        let front = i % 3 == 0;
        let a = t - i as f32 * 0.16;
        if a < 0.0 {
            continue;
        }
        let q = a / 1.6;
        if q >= 1.0 {
            continue;
        }
        let s = u * (1.7 + a * 1.5 + rnd(i, 1) * 0.6);
        let x = (((i * 3) % 7) as f32 + 0.5) / 7.0 * w + (a * 2.2 + i as f32 * 2.0).sin() * u * 0.35 + a * u * 0.35;
        let y = u * 0.1 - s * 0.42 - a * u * 0.6;
        let alpha = bell(q * 0.9 + 0.05) * if front { 0.55 } else { 0.8 } * unit((LIFE - t) / 0.5);
        let color = d.col(i);
        let sx = if i % 2 == 1 { -0.8 } else { 0.8 };
        d.put(front, Art::Wisp, color, x, y, s, (a * 1.7 + i as f32).sin() * 0.18, alpha, sx, 1.15);
    }
    for i in 0..14 {
        let a = t - i as f32 * 0.09;
        if a < 0.0 {
            continue;
        }
        let q = a / (1.3 + rnd(i, 2) * 0.5);
        if q >= 1.0 {
            continue;
        }
        let x = rnd(i, 3) * w + (a * 2.0 + i as f32).sin() * u * 0.6 + a * u * 0.8;
        let y = -a * u * (1.2 + rnd(i, 4));
        let color = d.col(i);
        let angle = a * (rnd(i, 6) - 0.5) * 2.0 + i as f32;
        d.dot(false, Art::Puff, color, x, y, u * (0.8 + a * 1.4), angle, bell(q) * 0.28 * unit((LIFE - t) / 0.5));
    }
}

/// Корона падает на слово, подпрыгивает и блестит.
pub(super) fn crown(d: &mut Draw, t: f32, w: f32, u: f32) {
    const FALL: f32 = 0.42;
    let cx = w / 2.0;
    let s = u * 2.0;
    let rest = -s * 0.3;
    let a = t - FALL;
    let y = if t < FALL { rest - u * 2.6 * (1.0 - (t / FALL).powi(2)) } else { rest - (a * 8.5).sin().abs() * u * 0.75 * (-a * 3.5).exp() };
    let hit = bell(a / 0.16);
    let rot = if t < FALL { -0.5 * (1.0 - t / FALL) + 0.12 } else { 0.12 * (a * 9.0).cos() * (-a * 3.0).exp() };
    let first = d.col(0);
    if a > 0.0 {
        let g = out(a / 0.5);
        d.glow(false, first, cx, rest, u * 5.0, u * 4.0, life(t) * 0.6);
        for k in 0..12 {
            let an = k as f32 * TAU / 12.0 + t * 0.4;
            let far = u * 1.7 * g;
            d.dot(false, Art::Ray, first, cx + an.cos() * far, rest + an.sin() * far, far, an + PI / 2.0, life(t) * 0.6);
        }
    }
    let alpha = unit(t / 0.12) * unit((LIFE - t) / 0.5);
    d.put(true, Art::Crown, first, cx, y + hit * u * 0.18, s, rot - 0.06, alpha, 1.0 + 0.2 * hit, 1.0 - 0.22 * hit);
    for i in 0..9 {
        let q = (a - rnd(i, 1) * 0.9) / 0.65;
        if q <= 0.0 || q >= 1.0 {
            continue;
        }
        let x = cx + (rnd(i, 2) - 0.5) * (w + u * 3.0);
        let y = rest - u * 1.3 + rnd(i, 3) * u * 2.0;
        let color = d.col(i);
        d.dot(true, Art::Star, color, x, y, u * (0.3 + rnd(i, 4) * 0.6) * bell(q), q, bell(q));
    }
}
