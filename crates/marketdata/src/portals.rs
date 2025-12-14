use std::time::Duration;

use anyhow::{Context, Result};
use serde::Deserialize;

pub async fn fetch_eth_price(api_key: &str) -> Result<f64> {
    let url = "https://api.portals.fi/v2/tokens?platforms=native&networks=ethereum";

    let client = reqwest::Client::new();
    let resp = client
        .get(url)
        .header("Authorization", format!("Bearer {}", api_key))
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .context("sending Portals ETH price request")?
        .error_for_status()
        .context("non-200 HTTP status from Portals price API")?;

    #[derive(Deserialize)]
    struct Token {
        price: f64,
    }

    #[derive(Deserialize)]
    struct TokensResp {
        tokens: Vec<Token>,
    }

    let parsed: TokensResp = resp.json().await.context("decoding Portals price JSON")?;
    let token = parsed
        .tokens
        .get(0)
        .ok_or_else(|| anyhow::anyhow!("Portals response has no tokens"))?;

    Ok(token.price)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_fetch_eth_price() {
        let api_key = std::env::var("PORTALS_API_KEY")
            .unwrap_or_else(|_| "bb4e05a2-9e36-401b-a18f-22ee6066a8b5".to_string());

        match fetch_eth_price(&api_key).await {
            Ok(price) => {
                println!("✅ ETH price: ${:.2}", price);
                assert!(price > 0.0, "Price should be positive");
            }
            Err(e) => {
                eprintln!("❌ Failed to fetch ETH price: {:?}", e);
                panic!("API test failed");
            }
        }
    }
}