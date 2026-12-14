use cadre::{Config, Result, define};
use serde::Deserialize;

/// Settings for the branding shown in pages and emails.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrandConfig {
    pub company_name: String,
    pub support_email: String,
}

impl define::Config for BrandConfig {
    const PATH: &'static str = "services.branding";
}

/// Application branding shared by HTTP handlers and jobs.
#[derive(Clone, Debug)]
pub struct BrandService(BrandConfig);

impl define::Service for BrandService {
    type Inputs = Option<Config<BrandConfig>>;

    fn boot(config: Self::Inputs) -> Result<Self> {
        Ok(config.map(|Config(brand)| Self(brand)).unwrap_or_default())
    }
}

impl Default for BrandService {
    fn default() -> Self {
        Self(BrandConfig {
            company_name: "Backroom".into(),
            support_email: "support@backroom.example".into(),
        })
    }
}

impl BrandService {
    pub fn company_name(&self) -> &str {
        &self.0.company_name
    }

    pub fn support_email(&self) -> &str {
        &self.0.support_email
    }
}
