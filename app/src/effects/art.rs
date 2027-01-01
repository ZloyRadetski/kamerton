//! Рисунки частиц из демо. Каждый SVG растеризуется один раз для своего цвета.

use resvg::{tiny_skia, usvg};
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use std::collections::HashMap;

pub type Rgb = [u8; 3];

const WHITE: Rgb = [255, 255, 255];
const HEART: &str = "M50 89C20 69 6 52 6 33C6 19 17 9 30 9c9 0 16 5 20 12c4-7 11-12 20-12c13 0 24 10 24 24c0 19-14 36-44 56z";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Art {
    Glow,
    Heart,
    Outline,
    Flame,
    Ember,
    Streak,
    Drop,
    Ripple,
    Flake,
    Bill,
    Coin,
    Feather,
    Bird,
    Bubble,
    Star,
    Moon,
    Comet,
    Ray,
    Note1,
    Note2,
}

pub fn mix(a: Rgb, b: Rgb, k: f32) -> Rgb {
    std::array::from_fn(|i| (f32::from(a[i]) + (f32::from(b[i]) - f32::from(a[i])) * k).round() as u8)
}

pub fn light(c: Rgb) -> Rgb {
    mix(c, WHITE, 0.5)
}

fn dark(c: Rgb) -> Rgb {
    mix(c, [0, 0, 0], 0.28)
}

fn hex(c: Rgb) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

fn linear(id: &str, from: &str, to: &str, axis: [f32; 4]) -> String {
    let [x1, y1, x2, y2] = axis;
    format!(
        "<linearGradient id='{id}' x1='{x1}' y1='{y1}' x2='{x2}' y2='{y2}'>\
         <stop offset='0' stop-color='{from}'/><stop offset='1' stop-color='{to}'/></linearGradient>"
    )
}

const DOWN: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

/// SVG в поле 100×100.
fn svg(art: Art, color: Rgb) -> String {
    let (c, li, dk) = (hex(color), hex(light(color)), hex(dark(color)));
    let (defs, body) = match art {
        Art::Glow => (
            format!(
                "<radialGradient id='g'><stop offset='0' stop-color='{c}' stop-opacity='.85'/>\
                 <stop offset='.45' stop-color='{c}' stop-opacity='.3'/><stop offset='1' stop-color='{c}' stop-opacity='0'/></radialGradient>"
            ),
            "<circle cx='50' cy='50' r='50' fill='url(#g)'/>".to_owned(),
        ),
        Art::Heart => (
            linear("g", &li, &dk, [0.0, 0.0, 0.6, 1.0]),
            format!(
                "<path d='{HEART}' fill='url(#g)'/>\
                 <ellipse cx='28' cy='30' rx='12' ry='8' transform='rotate(-38 28 30)' fill='#fff' opacity='.65'/>"
            ),
        ),
        Art::Outline => (String::new(), format!("<path d='{HEART}' fill='none' stroke='{c}' stroke-width='3.5'/>")),
        Art::Flame => (
            linear("o", &dk, &c, DOWN) + &linear("i", &li, "#fff6c2", DOWN),
            "<path d='M52 2C58 26 84 40 82 66c-2 21-16 32-32 32S18 87 18 68c0-17 12-24 17-36c3 9 6 13 11 15C43 31 45 15 52 2z' fill='url(#o)'/>\
             <path d='M50 44c3 14 17 21 16 35c-1 11-8 17-16 17s-16-6-16-16c0-11 12-19 16-36z' fill='url(#i)'/>"
                .to_owned(),
        ),
        Art::Ember => (
            format!(
                "<radialGradient id='g'><stop offset='0' stop-color='#ffffff'/><stop offset='.25' stop-color='{li}'/>\
                 <stop offset='.55' stop-color='{c}' stop-opacity='.6'/><stop offset='1' stop-color='{c}' stop-opacity='0'/></radialGradient>"
            ),
            "<circle cx='50' cy='50' r='48' fill='url(#g)'/>".to_owned(),
        ),
        Art::Streak => (
            format!(
                "<linearGradient id='g' x1='0' y1='0' x2='0' y2='1'><stop offset='0' stop-color='{c}' stop-opacity='0'/>\
                 <stop offset='1' stop-color='{li}'/></linearGradient>"
            ),
            "<path d='M50 0C52 40 57 72 57 88a7 9 0 0 1-14 0C43 72 48 40 50 0z' fill='url(#g)'/>".to_owned(),
        ),
        Art::Drop => (
            linear("g", &li, &dk, DOWN),
            "<path d='M50 2C56 28 82 48 82 68a32 30 0 0 1-64 0C18 48 44 28 50 2z' fill='url(#g)'/>\
             <ellipse cx='36' cy='68' rx='6' ry='13' transform='rotate(18 36 68)' fill='#fff' opacity='.75'/>"
                .to_owned(),
        ),
        Art::Ripple => (String::new(), format!("<circle cx='50' cy='50' r='46' fill='none' stroke='{c}' stroke-width='8'/>")),
        Art::Flake => {
            let arms: String = (0..6)
                .map(|i| format!("<path transform='rotate({} 50 50)' d='M50 50V6M50 22l-11-11M50 22l11-11M50 36l-8-8M50 36l8-8'/>", i * 60))
                .collect();
            (
                String::new(),
                format!(
                    "<g stroke='{c}' stroke-width='8' stroke-linecap='round' fill='none'>{arms}</g>\
                     <circle cx='50' cy='50' r='7' fill='{c}'/>"
                ),
            )
        }
        Art::Bill => (
            linear("g", &hex(mix(color, WHITE, 0.2)), &dk, DOWN),
            format!(
                "<rect x='2' y='24' width='96' height='52' rx='6' fill='url(#g)'/>\
                 <rect x='9' y='31' width='82' height='38' rx='3' fill='none' stroke='{li}' stroke-width='2.5'/>\
                 <circle cx='50' cy='50' r='14' fill='{dk}'/>\
                 <path d='M56 44c-2-4-12-4-12 1s12 4 12 10s-10 6-12 2M50 39v22' fill='none' stroke='{li}' stroke-width='3' stroke-linecap='round'/>\
                 <circle cx='19' cy='50' r='4' fill='{li}'/><circle cx='81' cy='50' r='4' fill='{li}'/>"
            ),
        ),
        // Монета всегда золотая.
        Art::Coin => (
            linear("g", "#ffe680", "#d99a00", DOWN),
            "<circle cx='50' cy='50' r='46' fill='url(#g)'/>\
             <circle cx='50' cy='50' r='33' fill='none' stroke='#fff3b0' stroke-width='5'/>\
             <path d='M58 40c-3-6-17-6-17 2s17 5 17 15s-14 9-18 2M50 29v42' fill='none' stroke='#9a6a00' stroke-width='6' stroke-linecap='round'/>"
                .to_owned(),
        ),
        Art::Feather => (
            linear("g", "#ffffff", &c, [1.0, 0.0, 0.0, 1.0]),
            format!(
                "<path d='M92 8C60 8 30 28 22 58l9-2l-13 14c10 4 30 2 42-10l-10 1c16-6 30-20 33-32l-11 5c10-7 17-16 20-26z' fill='url(#g)'/>\
                 <path d='M8 94C30 66 54 38 86 13' fill='none' stroke='{c}' stroke-width='3' stroke-linecap='round'/>"
            ),
        ),
        Art::Bird => (
            String::new(),
            format!("<path d='M2 44C22 26 40 34 50 52C60 34 78 26 98 44C78 40 64 48 54 68q-4 6-8 0C36 48 22 40 2 44z' fill='{c}'/>"),
        ),
        Art::Bubble => (
            format!(
                "<radialGradient id='g' cx='.45' cy='.42' r='.55'><stop offset='.55' stop-color='{c}' stop-opacity='.04'/>\
                 <stop offset='1' stop-color='{c}' stop-opacity='.55'/></radialGradient>"
            ),
            format!(
                "<circle cx='50' cy='50' r='46' fill='url(#g)' stroke='{li}' stroke-width='2.5'/>\
                 <path d='M22 40C26 28 36 20 48 18' fill='none' stroke='#fff' stroke-width='6' stroke-linecap='round'/>\
                 <circle cx='70' cy='72' r='5' fill='#fff' opacity='.7'/>"
            ),
        ),
        Art::Star => (
            String::new(),
            format!(
                "<path d='M50 0C53 36 64 47 100 50C64 53 53 64 50 100C47 64 36 53 0 50C36 47 47 36 50 0z' fill='{c}'/>\
                 <circle cx='50' cy='50' r='9' fill='#fff'/>"
            ),
        ),
        Art::Moon => (
            linear("g", "#ffffff", &c, [0.0, 0.0, 1.0, 1.0]),
            format!(
                "<path d='M60 6A45 45 0 1 0 94 68A36 36 0 0 1 60 6z' fill='url(#g)'/>\
                 <circle cx='32' cy='42' r='6' fill='{c}' opacity='.5'/><circle cx='40' cy='70' r='9' fill='{c}' opacity='.4'/>"
            ),
        ),
        Art::Comet => (
            format!(
                "<linearGradient id='g' x1='0' y1='0' x2='1' y2='0'><stop offset='0' stop-color='{c}' stop-opacity='0'/>\
                 <stop offset='1' stop-color='#ffffff'/></linearGradient>"
            ),
            "<path d='M0 50L92 45a6 6 0 0 1 0 10z' fill='url(#g)'/><circle cx='92' cy='50' r='6' fill='#fff'/>".to_owned(),
        ),
        Art::Ray => (
            format!(
                "<linearGradient id='g' x1='0' y1='0' x2='0' y2='1'><stop offset='0' stop-color='{c}' stop-opacity='0'/>\
                 <stop offset='.7' stop-color='{c}' stop-opacity='.9'/><stop offset='1' stop-color='{c}' stop-opacity='0'/></linearGradient>"
            ),
            "<path d='M44 100L50 0L56 100z' fill='url(#g)'/>".to_owned(),
        ),
        Art::Note1 => (
            linear("g", &li, &c, DOWN),
            "<path d='M44 12c6 14 30 16 30 38c0 8-3 13-6 16c3-18-9-24-17-27v37c0 12-11 20-23 20S8 90 8 82s10-18 23-18c4 0 6 1 8 2V12z' fill='url(#g)'/>"
                .to_owned(),
        ),
        Art::Note2 => (
            linear("g", &li, &c, DOWN),
            "<path d='M32 16L92 6v64c0 9-8 15-18 15s-17-5-17-12s8-14 18-14c3 0 6 1 9 2V28L40 35v45c0 9-8 15-18 15S5 90 5 83s8-14 18-14c3 0 6 1 9 2z' fill='url(#g)'/>"
                .to_owned(),
        ),
    };
    format!("<svg xmlns='http://www.w3.org/2000/svg' width='100' height='100' viewBox='0 0 100 100'><defs>{defs}</defs>{body}</svg>")
}

/// Сторона картинки: крупным частицам больше, мягкому свечению хватает малого.
fn side(art: Art) -> u32 {
    match art {
        Art::Glow => 96,
        Art::Heart | Art::Outline | Art::Moon => 192,
        Art::Ember | Art::Drop | Art::Coin => 64,
        _ => 128,
    }
}

fn render(art: Art, color: Rgb) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    let tree = usvg::Tree::from_str(&svg(art, color), &usvg::Options::default()).ok()?;
    let side = side(art);
    let mut pixmap = tiny_skia::Pixmap::new(side, side)?;
    let scale = side as f32 / 100.0;
    resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    Some(SharedPixelBuffer::clone_from_slice(pixmap.data(), side, side))
}

#[derive(Default)]
pub struct Cache(HashMap<(Art, Rgb), Image>);

impl Cache {
    pub fn get(&mut self, art: Art, color: Rgb) -> Image {
        self.0.entry((art, color)).or_insert_with(|| render(art, color).map(Image::from_rgba8_premultiplied).unwrap_or_default()).clone()
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_drawing_renders_something() {
        use Art::*;
        for art in [
            Glow, Heart, Outline, Flame, Ember, Streak, Drop, Ripple, Flake, Bill, Coin, Feather, Bird, Bubble, Star, Moon, Comet, Ray,
            Note1, Note2,
        ] {
            let pixels = render(art, [255, 60, 90]).unwrap_or_else(|| panic!("{art:?} не разобран"));
            assert!(pixels.as_slice().iter().any(|p| p.a > 0), "{art:?} пустой");
        }
    }
}
