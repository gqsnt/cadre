//! Original local geometric printmaking SVG cover artwork for Gazette stories.
//! All artwork is authored locally as accessible inline SVG with zero external assets.

use topcoat::{
    context::Cx,
    view::{BoxView, ViewExt, view},
};

/// Renders an original editorial woodcut/printmaking SVG illustration for a story motif.
pub fn cover_art<'a>(cx: &'a Cx, motif: &'a str, title: &'a str, compact: bool) -> BoxView<'a> {
    let label = format!("Editorial illustration ({motif}) for {title}");
    let aspect_class = if compact {
        "block h-44 w-full object-cover"
    } else {
        "block h-64 w-full sm:h-80 object-cover"
    };

    match motif {
        "archipelago" => view! {
            <svg
                role="img"
                aria-label=(label)
                viewBox="0 0 800 440"
                preserveAspectRatio="xMidYMid slice"
                class=(aspect_class)
            >
                <rect width="800" height="440" fill="#17232c" />
                <circle cx="620" cy="112" r="56" fill="#d9c6a3" />
                <circle cx="638" cy="102" r="48" fill="#17232c" />
                <path d="M0 250 Q160 218 320 252 T640 242 T800 258 L800 440 L0 440 Z" fill="#233745" />
                <path d="M0 300 Q210 278 410 306 T800 294 L800 440 L0 440 Z" fill="#1b2c38" />
                <path d="M90 256 L195 190 L290 256 Z" fill="#8b3a2b" />
                <path d="M235 258 L355 210 L465 258 Z" fill="#a8533b" />
                <rect x="490" y="218" width="128" height="24" rx="2" fill="#efe4cf" />
                <rect x="518" y="198" width="54" height="20" fill="#d9c6a3" />
                <circle cx="534" cy="208" r="3" fill="#8b3a2b" />
                <circle cx="552" cy="208" r="3" fill="#8b3a2b" />
                <line x1="40" y1="340" x2="760" y2="340" stroke="#d9c6a3" stroke-opacity="0.35" stroke-width="2" />
                <line x1="120" y1="372" x2="680" y2="372" stroke="#d9c6a3" stroke-opacity="0.25" stroke-width="2" />
                <line x1="210" y1="402" x2="590" y2="402" stroke="#d9c6a3" stroke-opacity="0.2" stroke-width="2" />
            </svg>
        }
        .boxed(),
        "foundry" => view! {
            <svg
                role="img"
                aria-label=(label)
                viewBox="0 0 800 440"
                preserveAspectRatio="xMidYMid slice"
                class=(aspect_class)
            >
                <rect width="800" height="440" fill="#24201d" />
                <rect x="64" y="64" width="672" height="312" fill="none" stroke="#c8b79d" stroke-width="2" stroke-opacity="0.45" />
                <polygon points="140,350 280,120 420,350" fill="#8b3a2b" />
                <circle cx="520" cy="220" r="96" fill="none" stroke="#e4d6bd" stroke-width="18" />
                <circle cx="520" cy="220" r="42" fill="#c77d4b" />
                <rect x="140" y="346" width="520" height="18" fill="#e4d6bd" />
                <line x1="280" y1="70" x2="280" y2="350" stroke="#e4d6bd" stroke-width="2" stroke-dasharray="6 6" />
                <rect x="440" y="92" width="160" height="16" fill="#8b3a2b" />
            </svg>
        }
        .boxed(),
        "observatory" => view! {
            <svg
                role="img"
                aria-label=(label)
                viewBox="0 0 800 440"
                preserveAspectRatio="xMidYMid slice"
                class=(aspect_class)
            >
                <rect width="800" height="440" fill="#18202c" />
                <circle cx="400" cy="260" r="170" fill="none" stroke="#d9c6a3" stroke-opacity="0.25" stroke-width="1.5" />
                <circle cx="400" cy="260" r="120" fill="none" stroke="#d9c6a3" stroke-opacity="0.4" stroke-width="1.5" />
                <path d="M270 360 A130 130 0 0 1 530 360 Z" fill="#efe4cf" />
                <path d="M388 232 L428 232 L442 360 L374 360 Z" fill="#18202c" />
                <line x1="400" y1="260" x2="590" y2="96" stroke="#b64933" stroke-width="6" />
                <circle cx="170" cy="110" r="5" fill="#efe4cf" />
                <circle cx="240" cy="78" r="3" fill="#efe4cf" />
                <circle cx="622" cy="138" r="4" fill="#efe4cf" />
                <circle cx="668" cy="86" r="6" fill="#d9c6a3" />
                <line x1="60" y1="360" x2="740" y2="360" stroke="#8b3a2b" stroke-width="4" />
            </svg>
        }
        .boxed(),
        "ledger" => view! {
            <svg
                role="img"
                aria-label=(label)
                viewBox="0 0 800 440"
                preserveAspectRatio="xMidYMid slice"
                class=(aspect_class)
            >
                <rect width="800" height="440" fill="#efe6d5" />
                <rect x="110" y="54" width="280" height="332" fill="#faf6ee" stroke="#2c241d" stroke-width="3" />
                <rect x="410" y="54" width="280" height="332" fill="#faf6ee" stroke="#2c241d" stroke-width="3" />
                <line x1="400" y1="48" x2="400" y2="392" stroke="#8b3a2b" stroke-width="4" />
                <rect x="148" y="96" width="144" height="16" fill="#8b3a2b" />
                <rect x="148" y="132" width="204" height="8" fill="#2c241d" fill-opacity="0.75" />
                <rect x="148" y="154" width="188" height="8" fill="#2c241d" fill-opacity="0.55" />
                <rect x="148" y="176" width="204" height="8" fill="#2c241d" fill-opacity="0.55" />
                <rect x="148" y="198" width="160" height="8" fill="#2c241d" fill-opacity="0.55" />
                <circle cx="550" cy="196" r="70" fill="none" stroke="#8b3a2b" stroke-width="8" />
                <line x1="480" y1="196" x2="620" y2="196" stroke="#2c241d" stroke-width="2" />
                <line x1="550" y1="126" x2="550" y2="266" stroke="#2c241d" stroke-width="2" />
                <rect x="448" y="302" width="204" height="10" fill="#2c241d" fill-opacity="0.7" />
                <rect x="448" y="324" width="150" height="10" fill="#2c241d" fill-opacity="0.45" />
            </svg>
        }
        .boxed(),
        "botanical" => view! {
            <svg
                role="img"
                aria-label=(label)
                viewBox="0 0 800 440"
                preserveAspectRatio="xMidYMid slice"
                class=(aspect_class)
            >
                <rect width="800" height="440" fill="#233228" />
                <rect x="72" y="48" width="656" height="344" fill="none" stroke="#dfd3bc" stroke-width="2" stroke-opacity="0.5" />
                <path d="M400 370 C400 260 398 160 400 84" stroke="#dfd3bc" stroke-width="5" fill="none" />
                <ellipse cx="326" cy="272" rx="68" ry="26" transform="rotate(-24 326 272)" fill="#7d9575" />
                <ellipse cx="474" cy="242" rx="68" ry="26" transform="rotate(24 474 242)" fill="#9eb28f" />
                <ellipse cx="332" cy="176" rx="56" ry="22" transform="rotate(-26 332 176)" fill="#9eb28f" />
                <ellipse cx="468" cy="148" rx="56" ry="22" transform="rotate(26 468 148)" fill="#7d9575" />
                <circle cx="400" cy="96" r="24" fill="#c76646" />
            </svg>
        }
        .boxed(),
        _ => view! {
            <svg
                role="img"
                aria-label=(label)
                viewBox="0 0 800 440"
                preserveAspectRatio="xMidYMid slice"
                class=(aspect_class)
            >
                <rect width="800" height="440" fill="#e9dfc9" />
                <path d="M0 110 Q200 70 400 110 T800 110" fill="none" stroke="#2c241d" stroke-opacity="0.28" stroke-width="2" />
                <path d="M0 165 Q200 125 400 165 T800 165" fill="none" stroke="#2c241d" stroke-opacity="0.35" stroke-width="2" />
                <path d="M0 220 Q200 180 400 220 T800 220" fill="none" stroke="#8b3a2b" stroke-width="3" />
                <path d="M0 275 Q200 235 400 275 T800 275" fill="none" stroke="#2c241d" stroke-opacity="0.35" stroke-width="2" />
                <path d="M0 330 Q200 290 400 330 T800 330" fill="none" stroke="#2c241d" stroke-opacity="0.28" stroke-width="2" />
                <circle cx="400" cy="220" r="92" fill="none" stroke="#2c241d" stroke-width="3" />
                <circle cx="400" cy="220" r="14" fill="#8b3a2b" />
                <line x1="400" y1="60" x2="400" y2="380" stroke="#2c241d" stroke-width="2" stroke-dasharray="5 5" />
            </svg>
        }
        .boxed(),
    }
}
