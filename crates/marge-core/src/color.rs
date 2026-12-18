//! Colour maths, ported line for line from the oracle's `homeassistant.util.color`
//! and Python's `colorsys`.
//!
//! Lights report and accept colours in several spaces, and the oracle shows
//! every light's colour in all of them. Rounding differs between functions
//! and leaks into what users see, so each function repeats the original's
//! arithmetic in the original's order. The tests compare every function
//! with outputs recorded from the pinned release, bit for bit.

/// Python's `round(x)`: to the nearest whole number, halves to even.
pub fn py_round(x: f64) -> i64 {
    let r = x.round();
    let r = if (x - x.trunc()).abs() == 0.5 && r % 2.0 != 0.0 { r - x.signum() } else { r };
    r as i64
}

/// Python's `round(x)` as a float; None where Python raises (infinity, nan).
pub fn py_round_f64(x: f64) -> Option<f64> {
    if !x.is_finite() {
        return None;
    }
    let r = x.round();
    Some(if (x - x.trunc()).abs() == 0.5 && r % 2.0 != 0.0 { r - x.signum() } else { r })
}

/// Python's `round(x, digits)` for a float: the correctly rounded decimal,
/// halves to even on the exact binary value.
pub fn py_round_to(x: f64, digits: usize) -> f64 {
    // Python returns the float itself past the precision a double can
    // carry, and the formatting below accepts at most 65535 digits.
    if !x.is_finite() || digits > 400 {
        return x;
    }
    format!("{x:.digits$}").parse().expect("a formatted float parses")
}

/// Python's `a % b` for floats: the result takes the sign of `b`.
pub fn py_mod(a: f64, b: f64) -> f64 {
    let m = a % b;
    if m != 0.0 {
        if (b < 0.0) != (m < 0.0) { m + b } else { m }
    } else {
        0.0f64.copysign(b)
    }
}

/// Python's `math.floor(1000000 / x)`.
fn floor_million_over(x: f64) -> Option<i64> {
    if x == 0.0 { None } else { Some((1_000_000.0 / x).floor() as i64) }
}

/// None where the original divides by zero.
pub fn mired_to_kelvin(mired: f64) -> Option<i64> {
    floor_million_over(mired)
}

/// None where the original divides by zero.
pub fn kelvin_to_mired(kelvin: f64) -> Option<i64> {
    floor_million_over(kelvin)
}

/// `colorsys.rgb_to_hsv`, on components from 0 to 1.
pub fn colorsys_rgb_to_hsv(r: f64, g: f64, b: f64) -> (f64, f64, f64) {
    let maxc = r.max(g).max(b);
    let minc = r.min(g).min(b);
    let rangec = maxc - minc;
    let v = maxc;
    if minc == maxc {
        return (0.0, 0.0, v);
    }
    let s = rangec / maxc;
    let rc = (maxc - r) / rangec;
    let gc = (maxc - g) / rangec;
    let bc = (maxc - b) / rangec;
    let h = if r == maxc {
        bc - gc
    } else if g == maxc {
        2.0 + rc - bc
    } else {
        4.0 + gc - rc
    };
    (py_mod(h / 6.0, 1.0), s, v)
}

/// `colorsys.hsv_to_rgb`, on components from 0 to 1.
pub fn colorsys_hsv_to_rgb(h: f64, s: f64, v: f64) -> (f64, f64, f64) {
    if s == 0.0 {
        return (v, v, v);
    }
    let i = (h * 6.0).trunc();
    let f = (h * 6.0) - i;
    let p = v * (1.0 - s);
    let q = v * (1.0 - s * f);
    let t = v * (1.0 - s * (1.0 - f));
    match (i as i64).rem_euclid(6) {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    }
}

fn linear(c: f64) -> f64 {
    if c > 0.04045 { ((c + 0.055) / (1.0 + 0.055)).powf(2.4) } else { c / 12.92 }
}

/// `color_RGB_to_xy`.
pub fn rgb_to_xy(r: f64, g: f64, b: f64) -> (f64, f64) {
    if r + g + b == 0.0 {
        return (0.0, 0.0);
    }
    let (r, g, b) = (linear(r / 255.0), linear(g / 255.0), linear(b / 255.0));
    let x = r * 0.664511 + g * 0.154324 + b * 0.162028;
    let y = r * 0.283881 + g * 0.668433 + b * 0.047685;
    let z = r * 0.000088 + g * 0.072310 + b * 0.986039;
    (py_round_to(x / (x + y + z), 3), py_round_to(y / (x + y + z), 3))
}

/// `color_xy_to_RGB`, at full brightness. The arithmetic follows the
/// oracle's step for step, `255 / 255` included.
#[allow(clippy::eq_op)]
pub fn xy_to_rgb(vx: f64, vy: f64) -> [i64; 3] {
    let y = 255.0 / 255.0;
    let vy = vy.max(1e-11);
    let x = (y / vy) * vx;
    let z = (y / vy) * (1.0 - vx - vy);
    let r = x * 1.656492 - y * 0.354851 - z * 0.255038;
    let g = -x * 0.707196 + y * 1.655397 + z * 0.036152;
    let b = x * 0.051713 - y * 0.121364 + z * 1.011530;
    let gamma = |c: f64| if c <= 0.0031308 { 12.92 * c } else { (1.0 + 0.055) * c.powf(1.0 / 2.4) - 0.055 };
    let mut c = [gamma(r), gamma(g), gamma(b)].map(|c| if c > 0.0 { c } else { 0.0 });
    let max = c[0].max(c[1]).max(c[2]);
    if max > 1.0 {
        c = c.map(|v| v / max);
    }
    c.map(|v| (v * 255.0).trunc() as i64)
}

/// `color_RGB_to_hsv`: hue 0-360 and saturation and value 0-100, to three places.
pub fn rgb_to_hsv(r: f64, g: f64, b: f64) -> (f64, f64, f64) {
    let (h, s, v) = colorsys_rgb_to_hsv(r / 255.0, g / 255.0, b / 255.0);
    (py_round_to(h * 360.0, 3), py_round_to(s * 100.0, 3), py_round_to(v * 100.0, 3))
}

/// `color_RGB_to_hs`.
pub fn rgb_to_hs(r: f64, g: f64, b: f64) -> (f64, f64) {
    let (h, s, _) = rgb_to_hsv(r, g, b);
    (h, s)
}

/// `color_hs_to_RGB`, with the oracle's `100 / 100` for the value.
#[allow(clippy::eq_op)]
pub fn hs_to_rgb(h: f64, s: f64) -> [i64; 3] {
    let (r, g, b) = colorsys_hsv_to_rgb(h / 360.0, s / 100.0, 100.0 / 100.0);
    [py_round(r * 255.0), py_round(g * 255.0), py_round(b * 255.0)]
}

/// `color_xy_to_hs`.
pub fn xy_to_hs(x: f64, y: f64) -> (f64, f64) {
    let [r, g, b] = xy_to_rgb(x, y);
    rgb_to_hs(r as f64, g as f64, b as f64)
}

/// `color_hs_to_xy`.
pub fn hs_to_xy(h: f64, s: f64) -> (f64, f64) {
    let [r, g, b] = hs_to_rgb(h, s);
    rgb_to_xy(r as f64, g as f64, b as f64)
}

/// `match_max_scale`: scale `output` so its largest part equals the largest part of `input`.
fn match_max_scale<const N: usize>(input: &[f64], output: [f64; N]) -> [i64; N] {
    let max_in = input.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let max_out = output.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let factor = if max_out == 0.0 { 0.0 } else { max_in / max_out };
    output.map(|o| py_round(o * factor))
}

/// `color_rgb_to_rgbw`.
pub fn rgb_to_rgbw(r: f64, g: f64, b: f64) -> [i64; 4] {
    let w = r.min(g).min(b);
    match_max_scale(&[r, g, b], [r - w, g - w, b - w, w])
}

/// `color_rgbw_to_rgb`.
pub fn rgbw_to_rgb(r: f64, g: f64, b: f64, w: f64) -> [i64; 3] {
    match_max_scale(&[r, g, b, w], [r + w, g + w, b + w])
}

/// The cold and warm ends of a light's range, in mireds.
fn mired_bounds(min_kelvin: f64, max_kelvin: f64) -> Option<(i64, i64)> {
    Some((kelvin_to_mired(max_kelvin)?, kelvin_to_mired(min_kelvin)?))
}

/// `color_rgb_to_rgbww`. None where the original divides by zero.
pub fn rgb_to_rgbww(r: f64, g: f64, b: f64, min_kelvin: f64, max_kelvin: f64) -> Option<[i64; 5]> {
    let (min_mireds, max_mireds) = mired_bounds(min_kelvin, max_kelvin)?;
    let mired_range = max_mireds - min_mireds;
    let midpoint = min_mireds as f64 + mired_range as f64 / 2.0;
    let kelvin = mired_to_kelvin(midpoint)?;
    let (wr, wg, wb) = temperature_to_rgb(kelvin as f64);
    let ratio = |c: f64, w: f64| if w != 0.0 { c / w } else { 0.0 };
    let white = ratio(r, wr).min(ratio(g, wg)).min(ratio(b, wb));
    let level = py_round(white * 255.0) as f64;
    Some(match_max_scale(&[r, g, b], [r - wr * white, g - wg * white, b - wb * white, level, level]))
}

/// `color_rgbww_to_rgb`. None where the original divides by zero.
pub fn rgbww_to_rgb(r: f64, g: f64, b: f64, cw: f64, ww: f64, min_kelvin: f64, max_kelvin: f64) -> Option<[i64; 3]> {
    let (min_mireds, max_mireds) = mired_bounds(min_kelvin, max_kelvin)?;
    let mired_range = max_mireds - min_mireds;
    let ratio = if cw + ww == 0.0 { 0.5 } else { ww / (cw + ww) };
    let mired = min_mireds as f64 + ratio * mired_range as f64;
    let kelvin = if mired != 0.0 { mired_to_kelvin(mired)? } else { 0 };
    let (wr, wg, wb) = temperature_to_rgb(kelvin as f64);
    let white = cw.max(ww) / 255.0;
    Some(match_max_scale(&[r, g, b, cw, ww], [r + wr * white, g + wg * white, b + wb * white]))
}

fn clamp255(c: f64) -> f64 {
    let c = if c < 0.0 { 0.0 } else { c };
    if c > 255.0 { 255.0 } else { c }
}

/// `color_temperature_to_rgb`: Tanner Helland's approximation.
pub fn temperature_to_rgb(kelvin: f64) -> (f64, f64, f64) {
    let kelvin = kelvin.clamp(1000.0, 40000.0);
    let t = kelvin / 100.0;
    let red = if t <= 66.0 { 255.0 } else { clamp255(329.698727446 * (t - 60.0).powf(-0.1332047592)) };
    let green = clamp255(if t <= 66.0 {
        99.4708025861 * t.ln() - 161.1195681661
    } else {
        288.1221695283 * (t - 60.0).powf(-0.0755148492)
    });
    let blue = if t >= 66.0 {
        255.0
    } else if t <= 19.0 {
        0.0
    } else {
        clamp255(138.5177312231 * (t - 10.0).ln() - 305.0447927307)
    };
    (red, green, blue)
}

/// `color_temperature_to_hs`.
pub fn temperature_to_hs(kelvin: f64) -> (f64, f64) {
    let (r, g, b) = temperature_to_rgb(kelvin);
    rgb_to_hs(r, g, b)
}

/// `color_temperature_to_rgbww`: white channels for a temperature. None
/// where the original divides by zero.
pub fn temperature_to_rgbww(kelvin: f64, brightness: f64, min_kelvin: f64, max_kelvin: f64) -> Option<[i64; 5]> {
    let (min_mireds, max_mireds) = mired_bounds(min_kelvin, max_kelvin)?;
    let temperature = kelvin_to_mired(kelvin.max(min_kelvin).min(max_kelvin))?;
    let mired_range = max_mireds - min_mireds;
    if mired_range == 0 {
        return Some([0, 0, 0, 0, brightness as i64]);
    }
    let cold = ((max_mireds - temperature) as f64 / mired_range as f64) * brightness;
    let warm = brightness - cold;
    Some([0, 0, 0, py_round(cold), py_round(warm)])
}

/// `color_xy_to_temperature`: McCamy's approximation. None where the
/// original divides by zero, at y = 0.1858.
pub fn xy_to_temperature(x: f64, y: f64) -> Option<i64> {
    let d = 0.1858 - y;
    if d == 0.0 {
        return None;
    }
    let n = (x - 0.3320) / d;
    let cct = 437.0 * n.powf(3.0) + 3601.0 * n.powf(2.0) + 6861.0 * n + 5517.0;
    Some(cct.trunc() as i64)
}

/// A brightness from a device's scale (1 to `scale`) on Home Assistant's 1-255.
pub fn device_to_brightness(scale: f64, value: f64) -> i64 {
    py_round((value - 0.0) * 255.0 / scale + 0.0).clamp(1, 255)
}

/// A brightness on 1-255 on a device's scale, never below 1.
pub fn brightness_to_device(scale: f64, brightness: f64) -> i64 {
    py_round((brightness - 0.0) * scale / 255.0 + 0.0).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::Value;

    fn vectors() -> &'static Value {
        static V: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
        V.get_or_init(|| serde_json::from_str(include_str!("../tests/data/color_vectors.json")).unwrap())
    }

    fn nums(v: &Value) -> Vec<f64> {
        match v {
            Value::Array(a) => a.iter().map(|x| x.as_f64().unwrap()).collect(),
            x => vec![x.as_f64().unwrap()],
        }
    }

    /// Run `f` over a recorded table and compare outputs exactly. Returns
    /// how many rows were checked.
    fn check(name: &str, f: impl Fn(&[f64]) -> Option<Vec<f64>>) -> usize {
        let rows = vectors()[name].as_array().unwrap_or_else(|| panic!("no vectors for {name}"));
        let mut wrong = Vec::new();
        for row in rows {
            let input = nums(&row[0]);
            let want = if row[1].is_null() { None } else { Some(nums(&row[1])) };
            let got = f(&input);
            let same = match (&got, &want) {
                (Some(g), Some(w)) => g.len() == w.len() && g.iter().zip(w).all(|(a, b)| a.to_bits() == b.to_bits() || (a == b && *a == 0.0)),
                (None, None) => true,
                _ => false,
            };
            if !same {
                wrong.push(format!("{input:?}: got {got:?}, want {want:?}"));
            }
        }
        assert!(wrong.is_empty(), "{name}: {} of {} differ, first: {}", wrong.len(), rows.len(), wrong[..wrong.len().min(5)].join("; "));
        rows.len()
    }

    fn ints<const N: usize>(a: [i64; N]) -> Vec<f64> {
        a.iter().map(|x| *x as f64).collect()
    }

    #[test]
    fn matches_the_oracle_bit_for_bit() {
        assert_eq!(vectors()["home_assistant"], crate::HA_VERSION, "vectors are from another release; regenerate them");
        let mut n = 0;
        n += check("rgb_to_xy", |a| { let (x, y) = rgb_to_xy(a[0], a[1], a[2]); Some(vec![x, y]) });
        n += check("rgb_to_hs", |a| { let (h, s) = rgb_to_hs(a[0], a[1], a[2]); Some(vec![h, s]) });
        n += check("xy_to_rgb", |a| Some(ints(xy_to_rgb(a[0], a[1]))));
        n += check("xy_to_hs", |a| { let (h, s) = xy_to_hs(a[0], a[1]); Some(vec![h, s]) });
        n += check("hs_to_rgb", |a| Some(ints(hs_to_rgb(a[0], a[1]))));
        n += check("hs_to_xy", |a| { let (x, y) = hs_to_xy(a[0], a[1]); Some(vec![x, y]) });
        n += check("rgb_to_rgbw", |a| Some(ints(rgb_to_rgbw(a[0], a[1], a[2]))));
        n += check("rgbw_to_rgb", |a| Some(ints(rgbw_to_rgb(a[0], a[1], a[2], a[3]))));
        n += check("rgb_to_rgbww", |a| rgb_to_rgbww(a[0], a[1], a[2], a[3], a[4]).map(ints));
        n += check("rgbww_to_rgb", |a| rgbww_to_rgb(a[0], a[1], a[2], a[3], a[4], a[5], a[6]).map(ints));
        n += check("temperature_to_rgb", |a| { let (r, g, b) = temperature_to_rgb(a[0]); Some(vec![r, g, b]) });
        n += check("temperature_to_hs", |a| { let (h, s) = temperature_to_hs(a[0]); Some(vec![h, s]) });
        n += check("temperature_to_rgbww", |a| temperature_to_rgbww(a[0], a[1], a[2], a[3]).map(ints));
        n += check("xy_to_temperature", |a| xy_to_temperature(a[0], a[1]).map(|t| vec![t as f64]));
        n += check("mired_to_kelvin", |a| mired_to_kelvin(a[0]).map(|t| vec![t as f64]));
        n += check("kelvin_to_mired", |a| kelvin_to_mired(a[0]).map(|t| vec![t as f64]));
        n += check("round3", |a| Some(vec![py_round_to(a[0], 3)]));
        n += check("round6", |a| Some(vec![py_round_to(a[0], 6)]));
        n += check("hsv_from_colorsys", |a| { let (h, s, v) = colorsys_rgb_to_hsv(a[0], a[1], a[2]); Some(vec![h, s, v]) });
        n += check("device_to_brightness", |a| Some(vec![device_to_brightness(a[0], a[1]) as f64]));
        n += check("brightness_to_device", |a| Some(vec![brightness_to_device(a[0], a[1]) as f64]));
        assert!(n > 20_000, "only {n} vectors");
    }

    proptest! {
        /// Python's float modulo always lands in [0, b) for positive b.
        #[test]
        fn py_mod_range(a in -1e6..1e6f64, b in 0.001..1e3f64) {
            let m = py_mod(a, b);
            prop_assert!((0.0..=b).contains(&m) && m.is_sign_positive(), "{} % {} = {}", a, b, m);
        }

        /// Hue and saturation within range survive a trip through RGB to
        /// within what eight-bit channels can carry.
        #[test]
        fn hs_round_trip(h in 0.0..360.0f64, s in 0.0..=100.0f64) {
            let [r, g, b] = hs_to_rgb(h, s);
            prop_assert!([r, g, b].iter().all(|c| (0..=255).contains(c)));
            let (h2, s2) = rgb_to_hs(r as f64, g as f64, b as f64);
            prop_assert!((s - s2).abs() < 1.5, "{} {} -> {:?} -> {} {}", h, s, (r, g, b), h2, s2);
            if s > 5.0 {
                let dh = (h - h2).abs();
                prop_assert!(dh.min(360.0 - dh) < 1.0 + 60.0 / s, "{} {} -> {} {}", h, s, h2, s2);
            }
        }

        /// The colour maths never panics, whatever it is given.
        #[test]
        fn total(a in proptest::num::f64::ANY, b in proptest::num::f64::ANY, c in proptest::num::f64::ANY) {
            let _ = (rgb_to_xy(a, b, c), xy_to_rgb(a, b), rgb_to_hs(a, b, c), hs_to_xy(a, b), temperature_to_hs(a),
                     rgb_to_rgbww(a, b, c, 2000.0, 6535.0), rgbww_to_rgb(a, b, c, a, b, 2000.0, 6535.0),
                     xy_to_temperature(a, b), rgb_to_rgbw(a, b, c), rgbw_to_rgb(a, b, c, a));
        }
    }
}
