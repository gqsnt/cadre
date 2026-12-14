//! Original line drawings of the equipment, drawn for Borrow (no third-party artwork).
//! Static, trusted markup only; they use `currentColor` so they follow the theme.

#[cfg(test)]
const OPEN: &str = r#"<svg viewBox="0 0 160 110" xmlns="http://www.w3.org/2000/svg" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false">"#;

pub const CAMERA: &str = concat!(
    r#"<svg viewBox="0 0 160 110" xmlns="http://www.w3.org/2000/svg" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false">"#,
    r#"<rect x="18" y="32" width="124" height="62" rx="8"/><path d="M52 32l8-12h40l8 12"/>"#,
    r#"<circle cx="80" cy="63" r="22"/><circle cx="80" cy="63" r="14"/><circle cx="80" cy="63" r="5" stroke-dasharray="2 3"/>"#,
    r#"<rect x="26" y="40" width="16" height="9" rx="2"/><circle cx="126" cy="44" r="4"/><path d="M30 26h12"/><path d="M18 76h18M124 76h18"/>"#,
    "</svg>"
);

pub const KEYBOARD: &str = concat!(
    r#"<svg viewBox="0 0 160 110" xmlns="http://www.w3.org/2000/svg" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false">"#,
    r#"<rect x="8" y="34" width="144" height="46" rx="5"/><path d="M8 50h144"/>"#,
    r#"<path d="M20 50v30M32 50v30M44 50v30M56 50v30M68 50v30M80 50v30M92 50v30M104 50v30M116 50v30M128 50v30M140 50v30"/>"#,
    r#"<path d="M26 50v16M38 50v16M62 50v16M74 50v16M86 50v16M110 50v16M122 50v16" stroke-width="5"/>"#,
    r#"<circle cx="24" cy="42" r="3"/><circle cx="36" cy="42" r="3"/><path d="M110 42h30"/><path d="M30 80l-6 14M130 80l6 14"/>"#,
    "</svg>"
);

pub const GUITAR: &str = concat!(
    r#"<svg viewBox="0 0 160 110" xmlns="http://www.w3.org/2000/svg" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false">"#,
    r#"<path d="M46 52c-6-14-30-12-32 6-2 14 6 18 4 28-2 12 16 18 28 10 8-6 14-2 24-6 16-6 14-26 0-30-10-3-16-2-24-8z"/>"#,
    r#"<circle cx="44" cy="74" r="8"/><path d="M58 70l78-46"/><path d="M62 76l78-46"/><rect x="134" y="16" width="16" height="14" rx="3" transform="rotate(-30 142 23)"/>"#,
    r#"<path d="M30 82l10-6"/><path d="M88 52l4 6M102 44l4 6M116 36l4 6"/>"#,
    "</svg>"
);

pub const TENT: &str = concat!(
    r#"<svg viewBox="0 0 160 110" xmlns="http://www.w3.org/2000/svg" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false">"#,
    r#"<path d="M14 92L72 22l74 70z"/><path d="M72 22l-6 70M72 22l24 70"/><path d="M66 92l10-30 20 30"/>"#,
    r#"<path d="M6 92h148"/><path d="M14 92l-6 6M146 92l6 6"/><path d="M110 30l18-8M118 18l6 10" stroke-dasharray="3 4"/>"#,
    "</svg>"
);

pub const STOVE: &str = concat!(
    r#"<svg viewBox="0 0 160 110" xmlns="http://www.w3.org/2000/svg" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false">"#,
    r#"<rect x="54" y="58" width="52" height="34" rx="8"/><path d="M60 58v-6h40v6"/><path d="M48 52h64"/>"#,
    r#"<path d="M56 52l-14-8M104 52l14-8M80 52v-6"/><path d="M70 40c-4-8 6-10 2-18M84 40c-4-8 6-10 2-18"/>"#,
    r#"<path d="M106 76h20a6 6 0 0 1 6 6v10"/><rect x="34" y="20" width="30" height="16" rx="3"/><path d="M34 26h30"/>"#,
    "</svg>"
);

pub const LANTERN: &str = concat!(
    r#"<svg viewBox="0 0 160 110" xmlns="http://www.w3.org/2000/svg" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false">"#,
    r#"<path d="M66 18a14 10 0 0 1 28 0"/><rect x="62" y="22" width="36" height="10" rx="3"/><path d="M66 32v46M94 32v46"/>"#,
    r#"<rect x="60" y="78" width="40" height="14" rx="3"/><path d="M80 44c-6 8-6 18 0 24 6-6 6-16 0-24z"/>"#,
    r#"<path d="M48 54h-8M120 54h-8M52 38l-6-6M108 38l6-6" stroke-dasharray="2 3"/>"#,
    "</svg>"
);

/// Line drawing for a model's `drawing` key.
#[must_use]
pub fn drawing(key: &str) -> &'static str {
    match key {
        "camera" => CAMERA,
        "keyboard" => KEYBOARD,
        "guitar" => GUITAR,
        "tent" => TENT,
        "stove" => STOVE,
        "lantern" => LANTERN,
        _ => CAMERA,
    }
}

/// Simple map of the two desks for the home page.
pub const DESK_MAP: &str = concat!(
    r#"<svg viewBox="0 0 320 150" xmlns="http://www.w3.org/2000/svg" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" role="img" aria-labelledby="desk-map-title">"#,
    r#"<title id="desk-map-title">Sketch map: West Desk by the canal, East Desk by the market hall, twenty minutes apart on foot.</title>"#,
    r#"<path d="M10 122c40-10 80 6 120-4s90-18 180-2" stroke-dasharray="6 5"/>"#,
    r#"<path d="M40 30h240M40 70h240M100 14v120M220 14v120" opacity=".35"/>"#,
    r#"<path d="M72 58l14-12 14 12v18H72z"/><path d="M220 54l16-14 16 14v22h-32z"/>"#,
    r#"<path d="M104 68c30-12 78-12 112-4" stroke-dasharray="2 5"/>"#,
    r#"<text x="58" y="98" font-size="12" fill="currentColor" stroke="none" font-family="ui-serif, Georgia, serif">West Desk</text>"#,
    r#"<text x="208" y="98" font-size="12" fill="currentColor" stroke="none" font-family="ui-serif, Georgia, serif">East Desk</text>"#,
    r#"<text x="128" y="44" font-size="10" fill="currentColor" stroke="none" font-family="ui-sans-serif, sans-serif">20 min walk</text>"#,
    r#"<text x="24" y="142" font-size="10" fill="currentColor" stroke="none" font-family="ui-sans-serif, sans-serif">canal</text>"#,
    "</svg>"
);

#[cfg(test)]
mod tests {
    #[test]
    fn drawings_share_the_same_frame() {
        for art in [
            super::CAMERA,
            super::KEYBOARD,
            super::GUITAR,
            super::TENT,
            super::STOVE,
            super::LANTERN,
        ] {
            assert!(art.starts_with(super::OPEN));
            assert!(art.ends_with("</svg>"));
        }
    }
}
