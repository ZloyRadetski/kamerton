//! Значок эффекта для экрана выбора: несколько его же частиц, сложенных в картинку.

use super::art::{self, Art, Rgb};
use kamerton_core::effects::Motion;
use resvg::{tiny_skia, usvg};
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

const WHITE: Rgb = [255, 255, 255];
const GOLD: Rgb = [255, 210, 63];
const CLOUD: Rgb = [125, 134, 168];
const BREEZE: Rgb = [169, 184, 204];

/// Частица в поле 100×100: рисунок, цвет, центр, сторона и поворот в градусах.
type Part = (Art, Rgb, f32, f32, f32, f32);

fn parts(motion: Motion, colors: &[Rgb]) -> Vec<Part> {
    use Art::*;
    // Своим эффектам хватает и одного цвета.
    let c = |i: usize| colors.get(i % colors.len().max(1)).copied().unwrap_or(WHITE);
    match motion {
        Motion::Burst => vec![(Heart, c(0), 44.0, 56.0, 80.0, -8.0), (Heart, c(1), 80.0, 24.0, 34.0, 16.0)],
        Motion::Beat => vec![(Outline, c(1), 50.0, 52.0, 100.0, 0.0), (Heart, c(0), 50.0, 52.0, 62.0, 0.0)],
        Motion::Stamps => vec![(Lips, c(0), 50.0, 52.0, 98.0, -10.0)],
        Motion::Drip => vec![(Drop, c(0), 40.0, 56.0, 78.0, 0.0), (Drop, c(0), 76.0, 32.0, 40.0, 0.0)],
        Motion::Shatter => {
            vec![(Shard, c(0), 34.0, 36.0, 60.0, -20.0), (Shard, c(2), 70.0, 48.0, 48.0, 75.0), (Shard, c(0), 42.0, 74.0, 40.0, 190.0)]
        }
        Motion::Lashes => vec![(Lash, c(0), 27.0, 48.0, 52.0, 4.0), (Lash, c(0), 73.0, 48.0, 52.0, -4.0)],
        Motion::Bubbles => {
            vec![(Bubble, c(0), 38.0, 60.0, 66.0, 0.0), (Bubble, c(1), 72.0, 32.0, 46.0, 0.0), (Bubble, c(2), 80.0, 72.0, 26.0, 0.0)]
        }
        Motion::Wings => {
            vec![(WingL, c(1), 27.0, 60.0, 56.0, 6.0), (WingR, c(1), 73.0, 60.0, 56.0, -6.0), (Halo, c(0), 50.0, 26.0, 56.0, 0.0)]
        }
        Motion::Flames => vec![(Flame, c(0), 50.0, 50.0, 94.0, 0.0)],
        // Волны рисуются не частицами, см. `svg`.
        Motion::Wave => Vec::new(),
        Motion::Blooms => vec![(Bloom, c(0), 38.0, 44.0, 68.0, 0.0), (Bloom, c(1), 72.0, 70.0, 50.0, 20.0)],
        Motion::Night => vec![(Moon, c(0), 46.0, 52.0, 84.0, 0.0), (Star, WHITE, 80.0, 26.0, 28.0, 0.0)],
        Motion::Sparkle => vec![(Star, c(0), 44.0, 56.0, 80.0, 0.0), (Star, c(1), 80.0, 22.0, 32.0, 0.0)],
        Motion::Rays => (0..8).map(|i| (Ray, c(0), 50.0, 50.0, 100.0, i as f32 * 45.0)).collect(),
        Motion::Rain => vec![
            (Streak, c(0), 30.0, 72.0, 34.0, 12.0),
            (Streak, c(0), 52.0, 80.0, 34.0, 12.0),
            (Streak, c(0), 74.0, 72.0, 34.0, 12.0),
            (Cloud, CLOUD, 50.0, 36.0, 92.0, 0.0),
        ],
        Motion::Snow => vec![(Flake, c(1), 50.0, 50.0, 90.0, 0.0)],
        Motion::Lightning => vec![(Cloud, CLOUD, 50.0, 34.0, 96.0, 0.0), (Bolt, c(1), 50.0, 68.0, 62.0, 0.0)],
        Motion::Clouds => vec![(Cloud, c(0), 60.0, 40.0, 80.0, 0.0), (Cloud, c(1), 36.0, 66.0, 66.0, 0.0)],
        Motion::Gusts => {
            vec![(Gust, BREEZE, 52.0, 42.0, 100.0, 0.0), (Leaf, c(0), 30.0, 74.0, 26.0, -20.0), (Leaf, c(1), 70.0, 80.0, 22.0, 35.0)]
        }
        Motion::Wisps => vec![
            (Puff, c(0), 50.0, 70.0, 70.0, 0.0),
            (Wisp, c(0), 34.0, 44.0, 80.0, 0.0),
            (Wisp, c(0), 52.0, 40.0, 84.0, 0.0),
            (Wisp, c(0), 68.0, 46.0, 76.0, 0.0),
        ],
        Motion::Flutter => vec![(Bill, c(0), 46.0, 46.0, 92.0, -14.0), (Coin, GOLD, 72.0, 70.0, 44.0, 0.0)],
        Motion::Flyby => vec![(Feather, c(0), 50.0, 50.0, 94.0, 0.0)],
        Motion::Notes => vec![(Note2, c(1), 62.0, 40.0, 66.0, 8.0), (Note1, c(0), 30.0, 64.0, 60.0, -8.0)],
        Motion::Clock => {
            vec![(Dial, c(0), 50.0, 50.0, 94.0, 0.0), (Hand, c(0), 50.0, 50.0, 66.0, -55.0), (Hand, c(1), 50.0, 50.0, 76.0, 60.0)]
        }
        Motion::Confetti => vec![
            (Cone, c(0), 34.0, 66.0, 72.0, 0.0),
            (Confetti, c(1), 60.0, 20.0, 16.0, 30.0),
            (Confetti, c(2), 82.0, 32.0, 16.0, -40.0),
            (Confetti, c(3), 74.0, 56.0, 16.0, 70.0),
            (Confetti, c(4), 44.0, 18.0, 16.0, -20.0),
            (Confetti, c(1), 86.0, 72.0, 16.0, 15.0),
        ],
        Motion::Crown => vec![(Crown, c(0), 50.0, 52.0, 92.0, 0.0)],
    }
}

/// Рисунки частиц один в другом. У градиентов каждой свои имена, иначе цвета перепутаются.
fn svg(motion: Motion, colors: &[Rgb]) -> String {
    let mut body = String::new();
    for (k, (art, color, x, y, side, angle)) in parts(motion, colors).into_iter().enumerate() {
        let full = art::svg(art, color);
        let mut inner = full[full.find("<defs>").unwrap_or(0)..full.rfind("</svg>").unwrap_or(full.len())].to_owned();
        for id in ["g", "o", "i"] {
            inner =
                inner.replace(&format!("id='{id}'"), &format!("id='{id}{k}'")).replace(&format!("url(#{id})"), &format!("url(#{id}{k})"));
        }
        body += &format!(
            "<g transform='rotate({angle} {x} {y})'><svg x='{}' y='{}' width='{side}' height='{side}' viewBox='0 0 100 100' overflow='visible'>{inner}</svg></g>",
            x - side / 2.0,
            y - side / 2.0,
        );
    }
    match motion {
        Motion::Wave => {
            for (y, i) in [(36, 2), (56, 0), (76, 1)] {
                let [r, g, b] = colors[i % colors.len().max(1)];
                body += &format!(
                    "<path d='M4 {y}q12 -14 23 0t23 0t23 0t23 0' fill='none' stroke='#{r:02x}{g:02x}{b:02x}' stroke-width='8' stroke-linecap='round'/>"
                );
            }
        }
        Motion::Rays => {
            let [r, g, b] = art::mix(colors[0], colors[1 % colors.len()], 0.6);
            body += &format!("<circle cx='50' cy='50' r='21' fill='#{r:02x}{g:02x}{b:02x}'/>");
        }
        _ => {}
    }
    format!("<svg xmlns='http://www.w3.org/2000/svg' width='100' height='100' viewBox='0 0 100 100'>{body}</svg>")
}

/// Точки со стороной `side`; у выключенного эффекта — без цвета.
fn render(motion: Motion, colors: &[Rgb], side: u32, grey: bool) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    let tree = usvg::Tree::from_str(&svg(motion, colors), &usvg::Options::default()).ok()?;
    let mut pixmap = tiny_skia::Pixmap::new(side, side)?;
    let scale = side as f32 / 100.0;
    resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    let mut pixels = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(pixmap.data(), side, side);
    if grey {
        for p in pixels.make_mut_slice() {
            let luma = (0.2126 * f32::from(p.r) + 0.7152 * f32::from(p.g) + 0.0722 * f32::from(p.b)).round() as u8;
            (p.r, p.g, p.b) = (luma, luma, luma);
        }
    }
    Some(pixels)
}

pub fn icon(motion: Motion, colors: &[Rgb], side: u32, grey: bool) -> Image {
    render(motion, colors, side, grey).map(Image::from_rgba8_premultiplied).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use kamerton_core::effects::Matcher;

    #[test]
    fn every_effect_has_its_own_icon() {
        let matcher = Matcher::builtin();
        let mut seen: Vec<Vec<u8>> = Vec::new();
        for effect in matcher.effects() {
            let pixels = render(effect.motion, &effect.colors, 48, false).unwrap_or_else(|| panic!("{} не разобран", effect.id));
            let bytes: Vec<u8> = pixels.as_slice().iter().flat_map(|p| [p.r, p.g, p.b, p.a]).collect();
            assert!(pixels.as_slice().iter().any(|p| p.a > 0), "{} пустой", effect.id);
            assert!(!seen.contains(&bytes), "{} повторяет другой", effect.id);
            seen.push(bytes);
        }
    }

    #[test]
    fn one_color_is_enough_for_any_movement() {
        for effect in Matcher::builtin().effects() {
            assert!(render(effect.motion, &effect.colors[..1], 48, true).is_some(), "{}", effect.id);
        }
    }
}
