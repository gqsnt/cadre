use cadre::{ConfigSection, OptionalSection, Result, Service};
use serde::Deserialize;

/// Settings for the branding shown in pages and emails.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrandConfig {
    pub company_name: String,
    pub support_email: String,
}

impl ConfigSection for BrandConfig {
    const PATH: &'static str = "services.branding";
}

/// Application branding shared by HTTP handlers and jobs.
#[derive(Clone, Debug)]
pub struct BrandService(BrandConfig);

impl Service for BrandService {
    type Inputs = OptionalSection<BrandConfig>;

    fn boot(config: Option<BrandConfig>) -> Result<Self> {
        Ok(config.map(Self::from_config).unwrap_or_default())
    }
}

impl Default for BrandService {
    fn default() -> Self {
        Self::new()
    }
}

impl BrandService {
    pub fn new() -> Self {
        Self::from_config(BrandConfig {
            company_name: "Backroom".into(),
            support_email: "support@backroom.example".into(),
        })
    }

    pub fn from_config(config: BrandConfig) -> Self {
        Self(config)
    }

    pub fn company_name(&self) -> &str {
        &self.0.company_name
    }

    pub fn support_email(&self) -> &str {
        &self.0.support_email
    }
}
