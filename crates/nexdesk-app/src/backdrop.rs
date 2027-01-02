// NexDesk, ZNDX Software
//! The colours behind the main window.
use slint::{Image, Rgb8Pixel, SharedPixelBuffer};

/// Large enough for the edges, because Slint enlarges the picture without smoothing it.
const SIZE: (u32, u32) = (960, 600);

type Colour = [f32; 3];
/// Colours and where they are, in rising order.
type Stops = [(f32, Colour)];

/// After "Hologram" from gradientarchive.com: ribbons around the top right corner, with white edges.
const RIBBONS: [(f32, Colour); 14] = [
    (0.00, [184.0, 238.0, 222.0]),
    (0.22, [240.0, 190.0, 230.0]),
    (0.42, [236.0, 180.0, 226.0]),
    (0.56, [201.0, 168.0, 242.0]),
    (0.63, [246.0, 246.0, 250.0]),
    (0.67, [215.0, 204.0, 238.0]),
    (0.80, [244.0, 222.0, 192.0]),
    (0.91, [168.0, 198.0, 242.0]),
    (0.98, [246.0, 246.0, 250.0]),
    (1.02, [208.0, 212.0, 240.0]),
    (1.13, [240.0, 182.0, 222.0]),
    (1.22, [246.0, 246.0, 250.0]),
    (1.27, [215.0, 204.0, 235.0]),
    (1.60, [208.0, 200.0, 240.0]),
];

/// After "Blue Crossing" from the same place: the night sky down to the horizon.
const SKY: [(f32, Colour); 7] = [
    (0.00, [11.0, 13.0, 40.0]),
    (0.26, [19.0, 52.0, 149.0]),
    (0.42, [26.0, 66.0, 172.0]),
    (0.54, [69.0, 119.0, 210.0]),
    (0.61, [158.0, 200.0, 222.0]),
    (0.66, [44.0, 168.0, 112.0]),
    (0.75, [10.0, 11.0, 15.0]),
];
/// From the rim of the planet and inwards.
const PLANET: [(f32, Colour); 4] = [
    (0.00, [10.0, 11.0, 15.0]),
    (0.05, [124.0, 62.0, 62.0]),
    (0.12, [69.0, 100.0, 190.0]),
    (0.32, [26.0, 66.0, 172.0]),
];

fn colour_at(stops: &Stops, place: f32) -> Colour {
    let next = stops.partition_point(|s| s.0 <= place);
    let (Some(a), Some(b)) = (stops.get(next.wrapping_sub(1)), stops.get(next)) else {
        return stops[next.saturating_sub(1)].1;
    };
    let t = (place - a.0) / (b.0 - a.0);
    let t = t * t * (3.0 - 2.0 * t);
    std::array::from_fn(|i| a.1[i] + (b.1[i] - a.1[i]) * t)
}

/// `x` and `y` are shares of the window.
fn paint(dark: bool, x: f32, y: f32) -> Colour {
    if !dark {
        return colour_at(&RIBBONS, (x - 1.06).hypot((y + 0.30) * 0.85));
    }
    let depth = 1.18 - (x - 1.05).hypot(y - 1.90);
    if depth > 0.0 {
        colour_at(&PLANET, depth)
    } else {
        // The horizon bends a little.
        colour_at(&SKY, y + 0.10 * (x - 0.4) * (x - 0.4))
    }
}

/// Painted once: Slint would draw an SVG again for every frame.
pub fn picture(dark: bool) -> Image {
    let mut picture = SharedPixelBuffer::<Rgb8Pixel>::new(SIZE.0, SIZE.1);
    // A little grain, as in the originals. It also hides the steps between the colours.
    let mut noise = 1u32;
    for (i, pixel) in picture.make_mut_slice().iter_mut().enumerate() {
        let x = (i as u32 % SIZE.0) as f32 / SIZE.0 as f32;
        let y = (i as u32 / SIZE.0) as f32 / SIZE.1 as f32;
        noise ^= noise << 13;
        noise ^= noise >> 17;
        noise ^= noise << 5;
        let grain = (noise % 9) as f32 - 4.0;
        let [r, g, b] = paint(dark, x, y).map(|c| (c + grain).round() as u8);
        *pixel = Rgb8Pixel { r, g, b };
    }
    Image::from_rgb8(picture)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn over(below: Colour, colour: Colour, alpha: f32) -> Colour {
        std::array::from_fn(|i| below[i] + (colour[i] - below[i]) * alpha)
    }

    fn contrast(a: Colour, b: Colour) -> f32 {
        let light = |c: Colour| {
            let [r, g, b] = c.map(|c| (c / 255.0).powf(2.2));
            0.2126 * r + 0.7152 * g + 0.0722 * b + 0.05
        };
        let (a, b) = (light(a), light(b));
        a.max(b) / a.min(b)
    }

    /// The colours are from tokens.slint: `cover`, `panel`, `surface`, `text`, and then `text-2`,
    /// `warn`, `good`, `bad` and `accent-text`. Behind the window is the worst there can be: black in
    /// light mode, and white in dark mode.
    #[test]
    fn every_text_can_be_read_everywhere() {
        let white = [255.0; 3];
        let light = (
            [0.0; 3],
            (white, 0.46),
            (white, 0.62),
            [0x10191c, 0x364449, 0x6e3700, 0x0e5c25, 0x8f1a13, 0x064950],
        );
        let dark = (
            white,
            ([10.0, 11.0, 15.0], 0.65),
            ([226.0, 244.0, 250.0], 0.07),
            [0xf7fbfc, 0xd6dfe2, 0xfcd9b0, 0xa8f0bb, 0xffcdc8, 0xbdeef0],
        );
        for (is_dark, (behind, panel, surface, texts)) in [(false, light), (true, dark)] {
            let texts = texts.map(|c: u32| [c >> 16, c >> 8 & 0xff, c & 0xff].map(|c| c as f32));
            let mut worst = [(f32::MAX, 0); 3];
            for i in 0..10_000 {
                let (x, y) = ((i % 100) as f32 / 100.0, (i / 100) as f32 / 100.0);
                let cover = if is_dark { 0.65 } else { 0.75 };
                let bare = over(behind, paint(is_dark, x, y), cover);
                let on_panel = over(bare, panel.0, panel.1);
                let on_surface = over(on_panel, surface.0, surface.1);
                for (t, text) in texts.into_iter().enumerate() {
                    // The title bar has no panel. It only uses `text`, and is at most this high.
                    let grounds = [
                        on_panel,
                        on_surface,
                        if t == 0 && y < 0.12 { bare } else { on_panel },
                    ];
                    for (worst, ground) in worst.iter_mut().zip(grounds) {
                        *worst = if contrast(text, ground) < worst.0 {
                            (contrast(text, ground), t)
                        } else {
                            *worst
                        };
                    }
                }
            }
            assert!(worst.iter().all(|w| w.0 >= 4.5), "{is_dark} {worst:?}");
        }
    }
}
