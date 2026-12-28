// NexDesk, KG Tech
//! The soft colours behind the main window.
use slint::{Image, Rgb8Pixel, SharedPixelBuffer};

/// Neighbouring pixels differ by less than one step of colour, so the enlarged picture looks smooth.
const SIZE: (u32, u32) = (320, 200);

/// Painted once and small: Slint would draw an SVG again, in full size, for every frame.
pub fn picture(dark: bool) -> Image {
    let base: [u8; 3] = if dark { [20, 27, 31] } else { [226, 235, 238] };
    // Each glow: centre and radius as a share of the window, and its colour.
    let glows: [([f32; 4], [u8; 3]); 3] = if dark {
        [
            ([0.80, 1.06, 0.60, 0.60], [68, 51, 47]),
            ([0.98, 0.08, 0.55, 0.75], [43, 54, 88]),
            ([0.06, 0.02, 0.60, 0.70], [23, 73, 79]),
        ]
    } else {
        [
            ([0.78, 1.04, 0.60, 0.60], [241, 221, 205]),
            ([0.96, 0.10, 0.55, 0.75], [201, 213, 238]),
            ([0.08, 0.04, 0.60, 0.70], [185, 224, 226]),
        ]
    };
    let mut picture = SharedPixelBuffer::<Rgb8Pixel>::new(SIZE.0, SIZE.1);
    for (i, pixel) in picture.make_mut_slice().iter_mut().enumerate() {
        let x = (i as u32 % SIZE.0) as f32 / SIZE.0 as f32;
        let y = (i as u32 / SIZE.0) as f32 / SIZE.1 as f32;
        let mut rgb = base.map(f32::from);
        for ([cx, cy, rx, ry], colour) in glows {
            let distance = ((x - cx) / rx).hypot((y - cy) / ry);
            let strength = (1.0 - distance / 0.7).max(0.0);
            for (c, glow) in rgb.iter_mut().zip(colour) {
                *c += (f32::from(glow) - *c) * strength;
            }
        }
        let [r, g, b] = rgb.map(|c| c.round() as u8);
        *pixel = Rgb8Pixel { r, g, b };
    }
    Image::from_rgb8(picture)
}
