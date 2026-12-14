use cadre::{Cx, Result};
use topcoat::router::content::Css;

pub async fn stylesheet(_: &Cx) -> Result<Css<&'static str>> {
    Ok(Css(include_str!("../app.css")))
}
