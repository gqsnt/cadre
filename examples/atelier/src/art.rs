//! Original inline SVG illustrations drawn for Atelier (no external assets).
//! Each one is decorative (`aria-hidden`) and paired with a text label nearby.

use topcoat::view::Unescaped;

use crate::models::Discipline;

pub const HERO: &str = r##"<svg viewBox="0 0 640 420" xmlns="http://www.w3.org/2000/svg" aria-hidden="true" focusable="false" class="w-full h-auto">
<rect width="640" height="420" rx="36" fill="#f3e2cc"/>
<circle cx="520" cy="96" r="58" fill="#e7a64a"/>
<path d="M0 300 C120 250 220 330 340 290 S560 250 640 280 V420 H0Z" fill="#d9b38c"/>
<path d="M0 340 C140 300 260 380 400 340 S580 320 640 330 V420 H0Z" fill="#c66a42"/>
<g transform="translate(70 120)">
<rect x="0" y="120" width="190" height="26" rx="8" fill="#5b3a29"/>
<rect x="20" y="146" width="16" height="90" fill="#5b3a29"/><rect x="154" y="146" width="16" height="90" fill="#5b3a29"/>
<ellipse cx="95" cy="112" rx="70" ry="14" fill="#8a5a3c"/>
<path d="M60 112 C48 70 62 40 82 32 L108 32 C128 40 142 70 130 112Z" fill="#c8754b"/>
<path d="M78 32 C80 20 110 20 112 32" fill="none" stroke="#8a4a2c" stroke-width="6" stroke-linecap="round"/>
<path d="M66 78 C90 86 110 86 128 76" fill="none" stroke="#f3e2cc" stroke-width="4" stroke-linecap="round" opacity=".7"/>
<path d="M20 70 C30 58 44 60 52 72 L60 98" fill="none" stroke="#e9b48c" stroke-width="16" stroke-linecap="round"/>
<path d="M172 64 C160 54 146 58 140 70 L132 98" fill="none" stroke="#d59a72" stroke-width="16" stroke-linecap="round"/>
</g>
<g transform="translate(330 150)">
<rect x="0" y="40" width="120" height="84" rx="14" fill="#2f2621"/>
<rect x="14" y="26" width="38" height="20" rx="6" fill="#2f2621"/>
<circle cx="60" cy="82" r="30" fill="#4b6a5a"/><circle cx="60" cy="82" r="18" fill="#1d1916"/><circle cx="52" cy="74" r="6" fill="#f3e2cc" opacity=".6"/>
<rect x="92" y="52" width="16" height="9" rx="3" fill="#e7a64a"/>
</g>
<g transform="translate(480 190)">
<path d="M0 60 H120 L110 130 H10Z" fill="#6f8f6a"/>
<rect x="-6" y="48" width="132" height="16" rx="8" fill="#4f6b4b"/>
<path d="M30 36 C20 20 40 12 32 -4" fill="none" stroke="#fff6ea" stroke-width="5" stroke-linecap="round" opacity=".9"/>
<path d="M62 36 C52 20 72 12 64 -4" fill="none" stroke="#fff6ea" stroke-width="5" stroke-linecap="round" opacity=".9"/>
<path d="M94 36 C84 20 104 12 96 -4" fill="none" stroke="#fff6ea" stroke-width="5" stroke-linecap="round" opacity=".9"/>
</g>
<g transform="translate(250 60) rotate(-12)">
<rect x="0" y="0" width="120" height="34" rx="6" fill="#b98a5a"/>
<path d="M8 10 H112 M8 22 H90" stroke="#8a5a3c" stroke-width="3" stroke-linecap="round"/>
<rect x="34" y="-22" width="52" height="24" rx="8" fill="#5b3a29"/>
</g>
</svg>"##;

pub const CERAMICS: &str = r##"<svg viewBox="0 0 160 120" xmlns="http://www.w3.org/2000/svg" aria-hidden="true" focusable="false" class="w-full h-full">
<rect width="160" height="120" fill="#f1d3bd"/>
<circle cx="128" cy="26" r="14" fill="#e7a64a" opacity=".8"/>
<ellipse cx="80" cy="96" rx="58" ry="10" fill="#8a5a3c"/>
<rect x="68" y="98" width="24" height="22" fill="#5b3a29"/>
<path d="M54 92 C44 62 56 40 70 34 L90 34 C104 40 116 62 106 92Z" fill="#c8754b"/>
<path d="M66 34 C68 24 92 24 94 34" fill="none" stroke="#8a4a2c" stroke-width="5" stroke-linecap="round"/>
<path d="M58 64 C74 72 88 72 104 62" fill="none" stroke="#f6e4d3" stroke-width="3" stroke-linecap="round"/>
<path d="M22 58 C32 48 44 52 50 64" fill="none" stroke="#e9b48c" stroke-width="12" stroke-linecap="round"/>
</svg>"##;

pub const PHOTOGRAPHY: &str = r##"<svg viewBox="0 0 160 120" xmlns="http://www.w3.org/2000/svg" aria-hidden="true" focusable="false" class="w-full h-full">
<rect width="160" height="120" fill="#cfdcd2"/>
<path d="M0 92 L40 60 L70 82 L108 46 L160 92 V120 H0Z" fill="#8fae95"/>
<rect x="38" y="40" width="84" height="58" rx="10" fill="#2f2621"/>
<rect x="48" y="30" width="26" height="14" rx="4" fill="#2f2621"/>
<circle cx="80" cy="69" r="21" fill="#4b6a5a"/><circle cx="80" cy="69" r="12" fill="#1d1916"/>
<circle cx="74" cy="63" r="4" fill="#f3e2cc" opacity=".7"/>
<rect x="104" y="48" width="12" height="7" rx="2" fill="#e7a64a"/>
</svg>"##;

pub const WOODWORKING: &str = r##"<svg viewBox="0 0 160 120" xmlns="http://www.w3.org/2000/svg" aria-hidden="true" focusable="false" class="w-full h-full">
<rect width="160" height="120" fill="#ecd9b8"/>
<rect x="14" y="74" width="132" height="30" rx="4" fill="#b98a5a"/>
<path d="M20 84 C60 80 90 92 140 86 M20 96 C70 92 100 100 140 96" fill="none" stroke="#8a5a3c" stroke-width="2.5"/>
<g transform="rotate(-10 80 56)">
<rect x="36" y="46" width="88" height="22" rx="5" fill="#c66a42"/>
<rect x="56" y="30" width="34" height="18" rx="8" fill="#5b3a29"/>
<rect x="96" y="40" width="10" height="10" rx="5" fill="#5b3a29"/>
</g>
<path d="M118 72 C126 60 138 62 140 70 C134 66 126 68 122 76Z" fill="#e9c79c"/>
</svg>"##;

pub const COOKING: &str = r##"<svg viewBox="0 0 160 120" xmlns="http://www.w3.org/2000/svg" aria-hidden="true" focusable="false" class="w-full h-full">
<rect width="160" height="120" fill="#f5e0c2"/>
<path d="M36 60 H124 L116 104 H44Z" fill="#6f8f6a"/>
<rect x="28" y="52" width="104" height="12" rx="6" fill="#4f6b4b"/>
<path d="M60 44 C52 32 66 26 60 12 M80 44 C72 32 86 26 80 12 M100 44 C92 32 106 26 100 12" fill="none" stroke="#c66a42" stroke-width="4" stroke-linecap="round"/>
<circle cx="140" cy="96" r="10" fill="#d0473a"/><path d="M140 86 C142 80 146 80 148 82" stroke="#4f6b4b" stroke-width="3" fill="none"/>
<path d="M10 100 C16 90 24 90 28 100Z" fill="#e7a64a"/>
</svg>"##;

pub const EMPTY: &str = r##"<svg viewBox="0 0 160 120" xmlns="http://www.w3.org/2000/svg" aria-hidden="true" focusable="false" class="w-40 h-auto">
<ellipse cx="80" cy="100" rx="54" ry="8" fill="#e5cdb3"/>
<path d="M50 96 C40 70 52 50 66 44 L94 44 C108 50 120 70 110 96Z" fill="none" stroke="#c8754b" stroke-width="4" stroke-dasharray="6 6"/>
<path d="M64 44 C66 34 94 34 96 44" fill="none" stroke="#c8754b" stroke-width="4" stroke-linecap="round"/>
</svg>"##;

#[must_use]
pub fn discipline(d: Discipline) -> Unescaped<&'static str> {
    Unescaped::new_unchecked(match d {
        Discipline::Ceramics => CERAMICS,
        Discipline::Photography => PHOTOGRAPHY,
        Discipline::Woodworking => WOODWORKING,
        Discipline::Cooking => COOKING,
    })
}

#[must_use]
pub fn hero() -> Unescaped<&'static str> {
    Unescaped::new_unchecked(HERO)
}

#[must_use]
pub fn empty() -> Unescaped<&'static str> {
    Unescaped::new_unchecked(EMPTY)
}
