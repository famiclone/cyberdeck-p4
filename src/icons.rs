use embedded_graphics::{
    pixelcolor::Rgb666,
    prelude::*,
    primitives::{PrimitiveStyleBuilder, Rectangle},
};

// FontAwesome fa-wifi (15x12)
const WIFI_15X12: &[u16; 12] = &[
    0b0000_1111111_0000,
    0b0011_1000001_1100,
    0b0110_0000000_0110,
    0b1100_0111110_0011,
    0b0001_1100011_1000,
    0b0011_0000000_1100,
    0b0000_0111110_0000,
    0b0000_1100011_0000,
    0b0000_0000000_0000,
    0b0000_0011100_0000,
    0b0000_0111110_0000,
    0b0000_0011100_0000,
];

// FontAwesome fa-bluetooth-b (11x13)
const BT_11X13: &[u16; 13] = &[
    0b00000_11_0000,
    0b00000_111_000,
    0b01000_110_100,
    0b00110_110_010,
    0b00011_110_100,
    0b00001_111_000,
    0b00000_11_0000,
    0b00001_111_000,
    0b00011_110_100,
    0b00110_110_010,
    0b01000_110_100,
    0b00000_111_000,
    0b00000_11_0000,
];

// Міні-блискавка всередині батареї при живленні від USB (7x7)
const BOLT_7X7: &[u8; 7] = &[
    0b0001100,
    0b0011000,
    0b0111110,
    0b0001100,
    0b0011000,
    0b0110000,
    0b0000000,
];

fn draw_mask_u16<D: DrawTarget<Color = Rgb666>>(
    target: &mut D,
    x0: i32,
    y0: i32,
    width: u8,
    rows: &[u16],
    color: Rgb666,
) {
    let mut pixels = Vec::with_capacity(64);
    for (ry, &mask) in rows.iter().enumerate() {
        for rx in 0..(width as i32) {
            let bit = (width as i32) - 1 - rx;
            if (mask >> bit) & 1 != 0 {
                pixels.push(Pixel(Point::new(x0 + rx, y0 + ry as i32), color));
            }
        }
    }
    let _ = target.draw_iter(pixels);
}

pub fn draw_wifi_icon<D: DrawTarget<Color = Rgb666>>(
    target: &mut D,
    x: i32,
    y: i32,
    color: Rgb666,
) {
    draw_mask_u16(target, x, y, 15, WIFI_15X12, color);
}

pub fn draw_bt_icon<D: DrawTarget<Color = Rgb666>>(
    target: &mut D,
    x: i32,
    y: i32,
    color: Rgb666,
) {
    draw_mask_u16(target, x, y, 11, BT_11X13, color);
}

/// 3x5 digit glyphs (3 low bits per row, MSB = left pixel).
const DIGITS_3X5: [[u8; 5]; 10] = [
    [0b111, 0b101, 0b101, 0b101, 0b111],
    [0b010, 0b110, 0b010, 0b010, 0b111],
    [0b111, 0b001, 0b111, 0b100, 0b111],
    [0b111, 0b001, 0b111, 0b001, 0b111],
    [0b101, 0b101, 0b111, 0b001, 0b001],
    [0b111, 0b100, 0b111, 0b001, 0b111],
    [0b111, 0b100, 0b111, 0b101, 0b111],
    [0b111, 0b001, 0b010, 0b010, 0b010],
    [0b111, 0b101, 0b111, 0b101, 0b111],
    [0b111, 0b101, 0b111, 0b001, 0b111],
];

/// Малює іконку батареї (20x11 px): `percent = None` -> живлення від USB (з блискавкою),
/// `Some(0..=100)` -> пропорційна заливка рівня заряду. `show_percent` малює число
/// (без знаку `%`) по центру іконки.
pub fn draw_battery_icon<D: DrawTarget<Color = Rgb666>>(
    target: &mut D,
    x: i32,
    y: i32,
    percent: Option<u8>,
    normal_fg: Rgb666,
    bg: Rgb666,
    show_percent: bool,
) {
    let warn_color = Rgb666::new(60, 48, 8);
    let crit_color = Rgb666::new(62, 14, 18);

    let frame_color = match percent {
        Some(p) if p <= 15 => crit_color,
        Some(p) if p <= 30 => warn_color,
        _ => normal_fg,
    };

    // Корпус батареї (18x11) + плюсовий контакт справа (2x5)
    let _ = Rectangle::new(Point::new(x, y), Size::new(18, 11))
        .into_styled(
            PrimitiveStyleBuilder::new()
                .stroke_color(frame_color)
                .stroke_width(1)
                .fill_color(bg)
                .build(),
        )
        .draw(target);

    let _ = Rectangle::new(Point::new(x + 18, y + 3), Size::new(2, 5))
        .into_styled(PrimitiveStyleBuilder::new().fill_color(frame_color).build())
        .draw(target);

    match percent {
        Some(pct) => {
            let fill_w = ((pct.min(100) as u32) * 14 / 100).max(if pct > 0 { 1 } else { 0 });
            if fill_w > 0 {
                let _ = Rectangle::new(Point::new(x + 2, y + 2), Size::new(fill_w, 7))
                    .into_styled(PrimitiveStyleBuilder::new().fill_color(frame_color).build())
                    .draw(target);
            }
            if show_percent {
                let p = pct.min(100);
                let mut digits: Vec<usize> = Vec::with_capacity(3);
                if p >= 100 {
                    digits.extend([1, 0, 0]);
                } else if p >= 10 {
                    digits.extend([(p / 10) as usize, (p % 10) as usize]);
                } else {
                    digits.push(p as usize);
                }
                let total_w = digits.len() as i32 * 3 + (digits.len() as i32 - 1);
                let ox = x + 2 + (14 - total_w) / 2;
                let oy = y + 3;
                let mut px = Vec::with_capacity(48);
                for (di, &d) in digits.iter().enumerate() {
                    for (ry, &mask) in DIGITS_3X5[d].iter().enumerate() {
                        for rx in 0..3i32 {
                            if (mask >> (2 - rx)) & 1 != 0 {
                                let gx = ox + di as i32 * 4 + rx;
                                // Contrast: bg over the filled part, frame color over the empty part
                                let over_fill = (gx - (x + 2)) < fill_w as i32;
                                let c = if over_fill { bg } else { frame_color };
                                px.push(Pixel(Point::new(gx, oy + ry as i32), c));
                            }
                        }
                    }
                }
                let _ = target.draw_iter(px);
            }
        }
        None => {
            // Заповнена батарея + вирізана блискавка (режим USB живлення)
            let _ = Rectangle::new(Point::new(x + 2, y + 2), Size::new(14, 7))
                .into_styled(PrimitiveStyleBuilder::new().fill_color(normal_fg).build())
                .draw(target);
            let mut bolt_px = Vec::with_capacity(24);
            for (ry, &mask) in BOLT_7X7.iter().enumerate() {
                for rx in 0..7i32 {
                    let bit = 6 - rx;
                    if (mask >> bit) & 1 != 0 {
                        bolt_px.push(Pixel(Point::new(x + 5 + rx, y + 2 + ry as i32), bg));
                    }
                }
            }
            let _ = target.draw_iter(bolt_px);
        }
    }
}
