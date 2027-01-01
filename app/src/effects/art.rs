//! Рисунки частиц из демо. Каждый SVG растеризуется один раз для своего цвета.

use resvg::{tiny_skia, usvg};
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use std::collections::HashMap;

pub type Rgb = [u8; 3];

const WHITE: Rgb = [255, 255, 255];
const WING: &str = "M6 74C14 36 46 12 97 8c-5 10-12 15-21 18c8 0 14-1 19-4c-5 13-15 20-28 22c7 2 12 2 17 0c-7 12-18 17-31 17c5 3 9 4 14 3c-12 11-33 16-61 10z";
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
    Lips,
    Lash,
    Bloom,
    Petal,
    Leaf,
    Gust,
    Bolt,
    Cloud,
    Halo,
    WingR,
    WingL,
    Crack,
    Shard,
    Dial,
    Hand,
    Cone,
    Confetti,
    Curl,
    Puff,
    Wisp,
    Crown,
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
pub(super) fn svg(art: Art, color: Rgb) -> String {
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
        Art::Lips => (
            linear("g", &li, &dk, DOWN),
            "<g fill='url(#g)'><path d='M2 47C14 40 26 20 38 22c6 1 9 6 12 6s6-5 12-6c12-2 24 18 36 25C84 47 70 49 50 49S16 47 2 47z'/>\
             <path d='M2 53C18 55 34 57 50 57s32-2 48-4C88 68 72 82 50 82S12 68 2 53z'/></g>\
             <path d='M30 62l3 13M45 64l1 14M60 63l-2 14M72 61l-4 11M34 31l3 12M64 30l-3 13' stroke='#fff' stroke-width='2.4' stroke-linecap='round' opacity='.4'/>"
                .to_owned(),
        ),
        Art::Lash => (
            String::new(),
            format!(
                "<path d='M10 38C22 62 36 68 50 68s28-6 40-30' fill='none' stroke='{c}' stroke-width='7' stroke-linecap='round'/>\
                 <path d='M16 47L5 55M29 61l-7 13M50 68v16M71 61l7 13M84 47l11 8' stroke='{c}' stroke-width='5' stroke-linecap='round'/>"
            ),
        ),
        Art::Bloom => {
            let petals: String = (0..5)
                .map(|i| {
                    format!(
                        "<path transform='rotate({} 50 50)' d='M50 50C30 40 24 14 38 6c6-3 9 1 12 5c3-4 6-8 12-5c14 8 8 34-12 44z' fill='url(#g)'/>",
                        i * 72
                    )
                })
                .collect();
            (
                format!(
                    "<linearGradient id='g' gradientUnits='userSpaceOnUse' x1='50' y1='4' x2='50' y2='50'>\
                     <stop offset='0' stop-color='{li}'/><stop offset='1' stop-color='{c}'/></linearGradient>"
                ),
                format!("{petals}<circle cx='50' cy='50' r='12' fill='#ffd23f'/><circle cx='50' cy='50' r='6' fill='#d98a00'/>"),
            )
        }
        Art::Petal => (
            linear("g", &li, &c, DOWN),
            "<path d='M50 94C18 72 14 30 32 12c8-8 14-2 18 6c4-8 10-14 18-6c18 18 14 60-18 82z' fill='url(#g)'/>".to_owned(),
        ),
        Art::Leaf => (
            linear("g", &li, &dk, [1.0, 0.0, 0.0, 1.0]),
            format!(
                "<path d='M6 94C6 40 40 8 94 6C96 58 62 94 6 94z' fill='url(#g)'/>\
                 <path d='M4 96C32 66 52 46 80 20M34 66V46M34 66h20M54 46V30M54 46h18' fill='none' stroke='{dk}' stroke-width='3' stroke-linecap='round'/>"
            ),
        ),
        Art::Gust => (
            format!(
                "<linearGradient id='g' gradientUnits='userSpaceOnUse' x1='0' y1='0' x2='86' y2='0'>\
                 <stop offset='0' stop-color='{c}' stop-opacity='0'/><stop offset='1' stop-color='{c}'/></linearGradient>"
            ),
            "<path d='M2 60C30 60 46 48 68 48c16 0 20-18 8-22c-10-3-15 9-6 12' fill='none' stroke='url(#g)' stroke-width='3.4' stroke-linecap='round'/>\
             <path d='M18 72C40 72 56 66 80 66' fill='none' stroke='url(#g)' stroke-width='2.4' stroke-linecap='round'/>"
                .to_owned(),
        ),
        Art::Bolt => {
            const MAIN: &str = "M56 2L38 32l18 6l-24 30l16 4l-16 27";
            (
                String::new(),
                format!(
                    "<g fill='none' stroke-linejoin='round' stroke-linecap='round'>\
                     <path d='{MAIN}' stroke='{c}' stroke-width='10' opacity='.45'/><path d='{MAIN}' stroke='{c}' stroke-width='5'/>\
                     <path d='M38 32l-18 12l4 12M48 72l20 10l2 14' stroke='{c}' stroke-width='2.6'/>\
                     <path d='{MAIN}' stroke='#fff' stroke-width='2.4'/></g>"
                ),
            )
        }
        Art::Cloud => (
            format!(
                "<linearGradient id='g' gradientUnits='userSpaceOnUse' x1='0' y1='20' x2='0' y2='76'>\
                 <stop offset='0' stop-color='{}'/><stop offset='1' stop-color='{c}'/></linearGradient>",
                hex(mix(color, WHITE, 0.35))
            ),
            "<path d='M20 74a17 17 0 0 1 0-34c2-1 4-1 6 0c2-13 12-20 23-20c11 0 19 7 22 17c2-1 4-1 6-1c11 0 20 9 20 19s-9 19-20 19z' fill='url(#g)'/>"
                .to_owned(),
        ),
        Art::Halo => (
            linear("g", "#fff8d0", &c, DOWN),
            format!(
                "<ellipse cx='50' cy='50' rx='44' ry='15' fill='none' stroke='{c}' stroke-width='11' opacity='.35'/>\
                 <ellipse cx='50' cy='50' rx='44' ry='15' fill='none' stroke='url(#g)' stroke-width='6'/>"
            ),
        ),
        Art::WingR | Art::WingL => {
            let wing = format!(
                "<path d='{WING}' fill='url(#g)'/>\
                 <path d='M12 68C32 46 56 34 82 27M18 70C36 58 56 52 74 50M22 72c14-5 28-6 42-3' fill='none' stroke='{c}' stroke-width='1.8' stroke-linecap='round'/>"
            );
            let body = if art == Art::WingL { format!("<g transform='translate(100 0) scale(-1 1)'>{wing}</g>") } else { wing };
            (linear("g", "#ffffff", &c, [1.0, 0.0, 0.0, 1.0]), body)
        }
        Art::Crack => (
            String::new(),
            format!(
                "<g fill='none' stroke='{c}' stroke-linejoin='bevel' stroke-linecap='round'>\
                 <path stroke-width='1.2' d='M50 50L44 44L45 37L36 28L37 17L31 6M50 50L58 45L60 38L72 33L75 24L88 17L97 15M50 50L61 52L68 58L83 56L99 63\
                 M50 50L53 60L63 68L62 78L70 92M50 50L43 57L44 66L33 74L32 86L23 98M50 50L39 49L30 54L18 50L1 55M50 50L41 42L27 39L20 30L6 27\
                 M50 50L52 38L49 28L57 16L55 3'/>\
                 <path stroke-width='.7' d='M36 28L24 22M72 33L86 38M68 58L70 70M33 74L20 72M30 54L22 66M57 16L66 8M45 37L52 38L60 38M61 52L53 60L43 57\
                 M30 54L27 39M63 68L83 56'/></g>"
            ),
        ),
        Art::Shard => (
            linear("g", "#ffffff", &c, [0.0, 0.0, 1.0, 1.0]),
            "<path d='M14 8L92 38L38 94z' fill='url(#g)' stroke='#fff' stroke-width='3' stroke-linejoin='round'/>".to_owned(),
        ),
        Art::Dial => {
            let ticks: String = (0..12)
                .map(|i| {
                    let (len, thick) = if i % 3 == 0 { (10.0, 3.6) } else { (5.0, 2.0) };
                    format!(
                        "<path transform='rotate({} 50 50)' d='M50 6v{len}' stroke='{c}' stroke-width='{thick}' stroke-linecap='round'/>",
                        i * 30
                    )
                })
                .collect();
            (
                String::new(),
                format!(
                    "<circle cx='50' cy='50' r='47' fill='none' stroke='{c}' stroke-width='3'/>\
                     <circle cx='50' cy='50' r='41' fill='{c}' opacity='.12'/>{ticks}"
                ),
            )
        }
        Art::Hand => (String::new(), format!("<path d='M50 5L54 52a4 4 0 0 1-8 0z' fill='{c}'/><circle cx='50' cy='50' r='5.5' fill='{c}'/>")),
        Art::Cone => (
            linear("g", &li, &c, [0.0, 0.0, 1.0, 1.0]),
            format!(
                "<path d='M14 96L40 22L78 60z' fill='url(#g)'/><ellipse cx='59' cy='41' rx='27' ry='8' transform='rotate(45 59 41)' fill='{dk}'/>\
                 <path d='M26 63l25 13M33 43l33 24' stroke='#fff' stroke-width='5' opacity='.7'/>"
            ),
        ),
        Art::Confetti => (String::new(), format!("<rect x='24' y='8' width='52' height='84' rx='8' fill='{c}'/>")),
        Art::Curl => (
            String::new(),
            format!("<path d='M50 4C84 14 84 28 50 36C16 44 16 58 50 66C80 73 80 86 54 96' fill='none' stroke='{c}' stroke-width='9' stroke-linecap='round'/>"),
        ),
        Art::Puff => (
            format!(
                "<radialGradient id='g'><stop offset='0' stop-color='{c}' stop-opacity='.7'/>\
                 <stop offset='.6' stop-color='{c}' stop-opacity='.35'/><stop offset='1' stop-color='{c}' stop-opacity='0'/></radialGradient>"
            ),
            "<g fill='url(#g)'><circle cx='40' cy='55' r='36'/><circle cx='62' cy='42' r='32'/><circle cx='60' cy='66' r='28'/></g>".to_owned(),
        ),
        Art::Wisp => {
            const PATH: &str = "M50 96C24 80 74 68 52 52C32 38 70 28 54 14C48 7 56 3 62 5";
            (
                format!(
                    "<linearGradient id='g' gradientUnits='userSpaceOnUse' x1='0' y1='96' x2='0' y2='4'>\
                     <stop offset='0' stop-color='{c}' stop-opacity='0'/><stop offset='.3' stop-color='{c}'/>\
                     <stop offset='1' stop-color='{c}' stop-opacity='0'/></linearGradient>"
                ),
                format!(
                    "<path d='{PATH}' fill='none' stroke='url(#g)' stroke-width='13' stroke-linecap='round' opacity='.3'/>\
                     <path d='{PATH}' fill='none' stroke='url(#g)' stroke-width='4' stroke-linecap='round'/>"
                ),
            )
        }
        Art::Crown => (
            linear("g", &li, &c, DOWN),
            format!(
                "<path d='M10 78L4 26l24 22L50 12l22 36l24-22l-6 52z' fill='url(#g)'/><rect x='10' y='76' width='80' height='14' rx='4' fill='{dk}'/>\
                 <circle cx='4' cy='24' r='6' fill='{li}'/><circle cx='50' cy='11' r='7' fill='{li}'/><circle cx='96' cy='24' r='6' fill='{li}'/>\
                 <circle cx='50' cy='60' r='8' fill='#ff3b63'/><circle cx='27' cy='65' r='5' fill='#4fb0ff'/>\
                 <circle cx='73' cy='65' r='5' fill='#4fb0ff'/><circle cx='47' cy='57' r='2.4' fill='#fff'/>"
            ),
        ),
    };
    format!("<svg xmlns='http://www.w3.org/2000/svg' width='100' height='100' viewBox='0 0 100 100'><defs>{defs}</defs>{body}</svg>")
}

/// Сторона картинки: крупным частицам больше, мягкому свечению хватает малого.
fn side(art: Art) -> u32 {
    match art {
        Art::Glow => 96,
        Art::Heart | Art::Outline | Art::Moon => 192,
        Art::Gust | Art::Bolt | Art::Cloud | Art::WingR | Art::WingL | Art::Dial | Art::Wisp | Art::Crown => 192,
        // Трещины растягиваются на всю строку, а линии в них тонкие.
        Art::Crack => 384,
        Art::Puff => 96,
        Art::Ember | Art::Drop | Art::Coin | Art::Confetti | Art::Shard => 64,
        _ => 128,
    }
}

/// `mirror` — отражение по горизонтали. Оно в самой картинке: так поворот элемента остаётся тем же, что в демо.
fn render(art: Art, color: Rgb, mirror: bool) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    let tree = usvg::Tree::from_str(&svg(art, color), &usvg::Options::default()).ok()?;
    let side = side(art);
    let mut pixmap = tiny_skia::Pixmap::new(side, side)?;
    let scale = side as f32 / 100.0;
    let place = if mirror {
        tiny_skia::Transform::from_row(-scale, 0.0, 0.0, scale, side as f32, 0.0)
    } else {
        tiny_skia::Transform::from_scale(scale, scale)
    };
    resvg::render(&tree, place, &mut pixmap.as_mut());
    Some(SharedPixelBuffer::clone_from_slice(pixmap.data(), side, side))
}

#[derive(Default)]
pub struct Cache(HashMap<(Art, Rgb, bool), Image>);

impl Cache {
    pub fn get(&mut self, art: Art, color: Rgb, mirror: bool) -> Image {
        self.0
            .entry((art, color, mirror))
            .or_insert_with(|| render(art, color, mirror).map(Image::from_rgba8_premultiplied).unwrap_or_default())
            .clone()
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
            Note1, Note2, Lips, Lash, Bloom, Petal, Leaf, Gust, Bolt, Cloud, Halo, WingR, WingL, Crack, Shard, Dial, Hand, Cone, Confetti,
            Curl, Puff, Wisp, Crown,
        ] {
            let pixels = render(art, [255, 60, 90], false).unwrap_or_else(|| panic!("{art:?} не разобран"));
            assert!(pixels.as_slice().iter().any(|p| p.a > 0), "{art:?} пустой");
        }
    }

    #[test]
    fn a_mirrored_drawing_is_flipped_left_to_right() {
        let (plain, mirrored) = (render(Art::Cone, [255, 60, 90], false).unwrap(), render(Art::Cone, [255, 60, 90], true).unwrap());
        let width = plain.width() as usize;
        let left = |pixels: &SharedPixelBuffer<Rgba8Pixel>| -> u64 {
            pixels.as_slice().chunks(width).flat_map(|row| &row[..width / 2]).map(|p| u64::from(p.a)).sum()
        };
        let all = |pixels: &SharedPixelBuffer<Rgba8Pixel>| -> u64 { pixels.as_slice().iter().map(|p| u64::from(p.a)).sum() };
        assert!(left(&plain).abs_diff(all(&mirrored) - left(&mirrored)) < all(&plain) / 100);
    }
}
