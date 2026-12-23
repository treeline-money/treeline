//! Investment holdings: positions reported by a provider for one account.

use rust_decimal::Decimal;

/// One position as reported by the provider.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Holding {
    pub name: Option<String>,
    pub ticker: Option<String>,
    pub cusip: Option<String>,
    pub isin: Option<String>,
    pub figi: Option<String>,
    pub quantity: Option<Decimal>,
    /// Price per unit, in `currency`.
    pub price: Option<Decimal>,
    /// Market value of the position.
    pub value: Option<Decimal>,
    /// Total cost basis of the position (not per unit).
    pub cost_basis: Option<Decimal>,
    pub currency: Option<String>,
}

/// All holdings of one provider account at the time of a sync.
#[derive(Debug, Clone, Default)]
pub struct HoldingsSnapshot {
    pub provider_account_id: String,
    /// Total value as reported by the provider.
    pub total_value: Option<Decimal>,
    pub currency: Option<String>,
    pub holdings: Vec<Holding>,
}

fn clean(v: &Option<String>) -> Option<String> {
    v.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Lowercase and collapse whitespace, for name-based keys.
pub fn normalize_security_name(name: &str) -> String {
    name.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

impl Holding {
    /// Stable identity for comparing a position over time: the first
    /// identifier present of CUSIP, ISIN, ticker, then the normalized name
    /// (`cusip:037833100`, `ticker:FNILX`, `name:vanguard target 2055`).
    pub fn security_key(&self) -> String {
        if let Some(c) = clean(&self.cusip) {
            return format!("cusip:{}", c.to_uppercase());
        }
        if let Some(i) = clean(&self.isin) {
            return format!("isin:{}", i.to_uppercase());
        }
        if let Some(t) = clean(&self.ticker) {
            return format!("ticker:{}", t.to_uppercase());
        }
        match clean(&self.name) {
            Some(n) => format!("name:{}", normalize_security_name(&n)),
            None => "unknown".to_string(),
        }
    }

    /// Key used when only the name is known (for continuity checks).
    pub fn name_key(&self) -> Option<String> {
        clean(&self.name).map(|n| format!("name:{}", normalize_security_name(&n)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(name: &str, ticker: Option<&str>, cusip: Option<&str>) -> Holding {
        Holding {
            name: Some(name.into()),
            ticker: ticker.map(Into::into),
            cusip: cusip.map(Into::into),
            ..Default::default()
        }
    }

    #[test]
    fn key_prefers_cusip_then_isin_then_ticker_then_name() {
        assert_eq!(
            h("APPLE INC", Some("AAPL"), Some("037833100")).security_key(),
            "cusip:037833100"
        );
        let mut x = h("APPLE INC", Some("aapl"), None);
        assert_eq!(x.security_key(), "ticker:AAPL");
        x.isin = Some("US0378331005".into());
        assert_eq!(x.security_key(), "isin:US0378331005");
        assert_eq!(
            h("  VANGUARD   TARGET 2055 ", None, Some("  ")).security_key(),
            "name:vanguard target 2055"
        );
        assert_eq!(Holding::default().security_key(), "unknown");
    }
}

/// One slice of a security's asset-class breakdown.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AllocationPart {
    /// stock, bond, real_estate, cash or other.
    pub asset_class: String,
    /// domestic, international, or None (not specified).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    /// Fraction of the security, 0-1.
    pub weight: rust_decimal::Decimal,
}
