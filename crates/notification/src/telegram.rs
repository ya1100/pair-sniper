use anyhow::{Context, Result};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::types::{BuyInfo, SellFailedInfo, SellInfo, TelegramConfig, TradeEvent};

/// Telegram Bot API client
#[derive(Clone)]
pub struct TelegramClient {
    config: TelegramConfig,
    client: Client,
    base_url: String,
}

#[derive(Debug, Serialize)]
struct SendMessageRequest {
    chat_id: String,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    parse_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    disable_notification: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct TelegramResponse {
    ok: bool,
    #[serde(default)]
    description: Option<String>,
}

impl TelegramClient {
    /// Create a new Telegram client
    pub fn new(config: TelegramConfig) -> Result<Self> {
        let client = Client::builder()
            .timeout(std::time::Duration::from_secs(config.timeout_secs))
            .build()
            .context("Failed to create HTTP client")?;

        let base_url = format!("https://api.telegram.org/bot{}", config.bot_token);

        Ok(Self {
            config,
            client,
            base_url,
        })
    }

    /// Send a notification for a trade event
    pub async fn notify(&self, event: TradeEvent) -> Result<()> {
        if !self.config.enabled {
            debug!("Telegram notifications disabled, skipping");
            return Ok(());
        }

        let message = self.format_message(event);
        self.send_message(&message).await
    }

    /// Send a raw message to Telegram
    async fn send_message(&self, text: &str) -> Result<()> {
        let url = format!("{}/sendMessage", self.base_url);

        let request = SendMessageRequest {
            chat_id: self.config.chat_id.clone(),
            text: text.to_string(),
            parse_mode: Some("HTML".to_string()),
            disable_notification: None,
        };

        let mut last_error = None;

        for attempt in 1..=self.config.retry_attempts {
            match self.try_send(&url, &request).await {
                Ok(_) => {
                    info!("Telegram notification sent successfully");
                    return Ok(());
                }
                Err(e) => {
                    warn!(
                        "Telegram notification attempt {}/{} failed: {}",
                        attempt, self.config.retry_attempts, e
                    );
                    last_error = Some(e);

                    if attempt < self.config.retry_attempts {
                        let delay = std::time::Duration::from_millis(500 * attempt as u64);
                        tokio::time::sleep(delay).await;
                    }
                }
            }
        }

        Err(last_error.unwrap_or_else(|| anyhow::anyhow!("All retry attempts failed")))
    }

    /// Single attempt to send a message
    async fn try_send(&self, url: &str, request: &SendMessageRequest) -> Result<()> {
        let response = self
            .client
            .post(url)
            .json(request)
            .send()
            .await
            .context("Failed to send HTTP request")?;

        let status = response.status();
        let body: TelegramResponse = response
            .json()
            .await
            .context("Failed to parse Telegram response")?;

        if !body.ok {
            let desc = body.description.unwrap_or_else(|| "Unknown error".to_string());
            anyhow::bail!("Telegram API error ({}): {}", status, desc);
        }

        Ok(())
    }

    /// Format a trade event into a human-readable message
    fn format_message(&self, event: TradeEvent) -> String {
        match event {
            TradeEvent::BuyExecuted(info) => self.format_buy_message(info),
            TradeEvent::SellCompleted(info) => self.format_sell_message(info),
            TradeEvent::SellFailed(info) => self.format_sell_failed_message(info)
        }
    }

    // fn format_buy_message(&self, info: BuyInfo) -> String {
    //     let timestamp = Self::format_timestamp(info.timestamp_ms);
    //     // let risk_badge = info
    //     //     .risk_level
    //     //     .map(|r| format!("Risk: {}", r))
    //     //     .unwrap_or_else(|| "Risk: N/A".to_string());
    //
    //     let risk_badge = "Risk: N/A".to_string();
    //
    //     let expected_tokens = info
    //         .expected_tokens
    //         .as_ref()
    //         .map(|t| format!("\n📦 Expected Tokens: {}", Self::format_number(t)))
    //         .unwrap_or_default();
    //
    //     let gas_info = info
    //         .gas_used_eth
    //         .map(|g| format!("\n⛽ Gas: {:.6} ETH", g))
    //         .unwrap_or_default();
    //
    //     format!(
    //         "🟢 <b>BUY EXECUTED</b>\n\
    //         \n\
    //         💎 Token: <code>{}</code>\n\
    //         📍 Pair: <code>{}</code>\n\
    //         💰 Amount: <b>{:.6} ETH</b>{}{}\n\
    //         🎯 {}\n\
    //         🔗 TX: <a href=\"https://etherscan.io/tx/{}\">View on Etherscan</a>\n\
    //         ⏰ {}\n\
    //         \n\
    //         <i>Position opened and monitoring started</i>",
    //         Self::format_address(&info.token_address),
    //         Self::format_address(&info.pair_address),
    //         info.amount_eth,
    //         expected_tokens,
    //         gas_info,
    //         risk_badge,
    //         info.tx_hash,
    //         timestamp
    //     )
    // }

    fn format_buy_message(&self, info: BuyInfo) -> String {
        let timestamp = Self::format_timestamp(info.timestamp_ms);
        // let risk_badge = info
        //     .risk_level
        //     .map(|r| {
        //         if r <= -50 {
        //             format!("🟢 Risk: {} (Excellent)", r)
        //         } else if r <= -20 {
        //             format!("🟢 Risk: {} (Very Good)", r)
        //         } else if r <= 0 {
        //             format!("🟡 Risk: {} (Good)", r)
        //         } else if r <= 20 {
        //             format!("🟡 Risk: {} (Low)", r)
        //         } else if r <= 40 {
        //             format!("🟠 Risk: {} (Medium)", r)
        //         } else {
        //             format!("🔴 Risk: {} (High)", r)
        //         }
        //     })
        //     .unwrap_or_else(|| "⚪ Risk: Unknown".to_string());

        let risk_badge = "Risk: N/A".to_string();

        let expected_tokens = info
            .expected_tokens
            .as_ref()
            .map(|t| format!("\n📦 Expected: {}", Self::format_number(t)))
            .unwrap_or_default();

        let gas_info = info
            .gas_used_eth
            .map(|g| format!("\n⛽ Gas: {:.6} ETH", g))
            .unwrap_or_default();

        format!(
            "🟢 <b>BUY EXECUTED</b>\n\
            \n\
            💰 Amount: <b>{:.6} ETH</b>{}{}\n\
            🎯 {}\n\
            \n\
            💎 Token:\n<code>{}</code>\n\
            \n\
            📍 Pair:\n<code>{}</code>\n\
            \n\
            🔗 <a href=\"https://etherscan.io/tx/{}\">View on Etherscan</a>\n\
            ⏰ {}\n\
            \n\
            <i>Position opened - monitoring started</i>",
            info.amount_eth,
            expected_tokens,
            gas_info,
            risk_badge,
            info.token_address,
            info.pair_address,
            info.tx_hash,
            timestamp
        )
    }


    // fn format_buy_message(&self, info: BuyInfo) -> String {
    //     let timestamp = Self::format_timestamp(info.timestamp_ms);
    //     // let risk_badge = info
    //     //     .risk_level
    //     //     .map(|r| {
    //     //         if r <= -50 {
    //     //             format!("🟢 Risk: {} (Excellent)", r)
    //     //         } else if r <= -20 {
    //     //             format!("🟢 Risk: {} (Very Good)", r)
    //     //         } else if r <= 0 {
    //     //             format!("🟡 Risk: {} (Good)", r)
    //     //         } else if r <= 20 {
    //     //             format!("🟡 Risk: {} (Low)", r)
    //     //         } else if r <= 40 {
    //     //             format!("🟠 Risk: {} (Medium)", r)
    //     //         } else {
    //     //             format!("🔴 Risk: {} (High)", r)
    //     //         }
    //     //     })
    //     //     .unwrap_or_else(|| "⚪ Risk: Unknown".to_string());
    //
    //     let risk_badge = "Risk: N/A".to_string();
    //
    //     let expected_tokens = info
    //         .expected_tokens
    //         .as_ref()
    //         .map(|t| format!("\n📦 Expected Tokens: {}", Self::format_number(t)))
    //         .unwrap_or_default();
    //
    //     let gas_info = info
    //         .gas_used_eth
    //         .map(|g| format!("\n⛽ Gas: {:.6} ETH", g))
    //         .unwrap_or_default();
    //
    //     format!(
    //         "🟢 <b>BUY EXECUTED</b>\n\
    //         \n\
    //         💎 Token: <code>{}</code>\n\
    //         📍 Pair: <code>{}</code>\n\
    //         💰 Amount: <b>{:.6} ETH</b>{}{}\n\
    //         🎯 {}\n\
    //         🔗 <a href=\"https://etherscan.io/tx/{}\">View on Etherscan</a>\n\
    //         ⏰ {}\n\
    //         \n\
    //         <i>Position opened and monitoring started</i>",
    //         Self::format_address(&info.token_address),
    //         Self::format_address(&info.pair_address),
    //         info.amount_eth,
    //         expected_tokens,
    //         gas_info,
    //         risk_badge,
    //         info.tx_hash,
    //         timestamp
    //     )
    // }


    // fn format_sell_message(&self, info: SellInfo) -> String {
    //     let timestamp = Self::format_timestamp(info.timestamp_ms);
    //     let profit_emoji = if info.profit_eth >= 0.0 { "📈" } else { "📉" };
    //     let profit_sign = if info.profit_eth >= 0.0 { "+" } else { "" };
    //
    //     let hold_duration = Self::format_duration(info.hold_duration_secs);
    //
    //     format!(
    //         "🔴 <b>SELL COMPLETED</b>\n\
    //         \n\
    //         💎 Token: <code>{}</code>\n\
    //         📍 Pair: <code>{}</code>\n\
    //         📦 Sold: {}\n\
    //         💰 Received: <b>{:.6} ETH</b>\n\
    //         {} Profit: <b>{}{:.6} ETH ({}{:.2}%)</b>\n\
    //         ⏳ Hold Time: {}\n\
    //         🔗 TX: <a href=\"https://etherscan.io/tx/{}\">View on Etherscan</a>\n\
    //         ⏰ {}\n\
    //         \n\
    //         <i>Position closed successfully</i>",
    //         Self::format_address(&info.token_address),
    //         Self::format_address(&info.pair_address),
    //         Self::format_number(&info.tokens_sold),
    //         info.eth_received,
    //         profit_emoji,
    //         profit_sign,
    //         info.profit_eth,
    //         profit_sign,
    //         info.profit_percent,
    //         hold_duration,
    //         info.tx_hash,
    //         timestamp
    //     )
    // }

    fn format_sell_message(&self, info: SellInfo) -> String {
        let timestamp = Self::format_timestamp(info.timestamp_ms);
        let profit_emoji = if info.profit_eth >= 0.0 { "📈" } else { "📉" };
        let profit_sign = if info.profit_eth >= 0.0 { "+" } else { "" };

        let hold_duration = Self::format_duration(info.hold_duration_secs);

        format!(
            "🔴 <b>SELL COMPLETED</b>\n\
            \n\
            💰 Received: <b>{:.6} ETH</b>\n\
            📦 Sold: {}\n\
            {} Profit: <b>{}{:.6} ETH ({}{:.2}%)</b>\n\
            ⏳ Hold: {}\n\
            \n\
            💎 Token:\n<code>{}</code>\n\
            \n\
            📍 Pair:\n<code>{}</code>\n\
            \n\
            🔗 <a href=\"https://etherscan.io/tx/{}\">View on Etherscan</a>\n\
            ⏰ {}\n\
            \n\
            <i>Position closed successfully</i>",
            info.eth_received,
            Self::format_number(&info.tokens_sold),
            profit_emoji,
            profit_sign,
            info.profit_eth,
            profit_sign,
            info.profit_percent,
            hold_duration,
            info.token_address,
            info.pair_address,
            info.tx_hash,
            timestamp
        )
    }

    fn format_sell_failed_message(&self, info: SellFailedInfo) -> String {
        let timestamp = Self::format_timestamp(info.timestamp_ms);

        format!(
            " <b>SELL FAILED</b>\n\
            \n\
            ⚠️ <b>Unable to execute sell after {} attempts</b>\n\
            \n\
             Token:\n<code>{}</code>\n\
            \n\
             Pair:\n<code>{}</code>\n\
            \n\
             Amount: {}\n\
             Last Error: <code>{}</code>\n\
            \n\
            ⏰ {}\n\
            \n\
            <i>⚠️ Position marked as failed and removed from queue.\nManual intervention may be required.</i>",
            info.retry_attempts,
            info.token_address,
            info.pair_address,
            Self::format_number(&info.tokens_amount),
            info.last_error,
            timestamp
        )
    }



    // Helper formatting functions
    // fn format_address(addr: &str) -> String {
    //     if addr.len() > 10 {
    //         format!("{}...{}", &addr[..6], &addr[addr.len() - 4..])
    //     } else {
    //         addr.to_string()
    //     }
    // }

    // fn format_address(addr: &str) -> String {
    //     // Remove "0x" prefix and any Debug formatting artifacts
    //     let clean = addr.trim_start_matches("0x").replace("\"", "");
    //     format!("0x{}", clean)
    // }


    // fn format_number(num_str: &str) -> String {
    //     // Try to parse and format with commas
    //     if let Ok(num) = num_str.parse::<f64>() {
    //         if num >= 1_000_000.0 {
    //             format!("{:.2}M", num / 1_000_000.0)
    //         } else if num >= 1_000.0 {
    //             format!("{:.2}K", num / 1_000.0)
    //         } else {
    //             format!("{:.2}", num)
    //         }
    //     } else {
    //         num_str.to_string()
    //     }
    // }

    fn format_number(num_str: &str) -> String {
        // Try to parse and format with commas
        if let Ok(num) = num_str.parse::<f64>() {
            // Handle very large numbers (likely decimal precision issues)
            if num >= 1e15 {
                // For tokens with 18 decimals, this might be the raw wei amount
                // Display as raw number with scientific notation
                format!("{:.2e}", num)
            } else if num >= 1_000_000_000.0 {
                format!("{:.2}B", num / 1_000_000_000.0)
            } else if num >= 1_000_000.0 {
                format!("{:.2}M", num / 1_000_000.0)
            } else if num >= 1_000.0 {
                format!("{:.2}K", num / 1_000.0)
            } else if num >= 0.01 {
                format!("{:.2}", num)
            } else if num > 0.0 {
                // Very small numbers
                format!("{:.6}", num)
            } else {
                "0".to_string()
            }
        } else {
            num_str.to_string()
        }
    }

    fn format_timestamp(ts_ms: i64) -> String {
        // Basic formatting - you can enhance this with chrono if needed
        let secs = ts_ms / 1000;
        let dt = time::OffsetDateTime::from_unix_timestamp(secs).unwrap_or_else(|_| {
            time::OffsetDateTime::now_utc()
        });

        dt.format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_else(|_| "Unknown".to_string())
    }

    fn format_duration(secs: u64) -> String {
        let hours = secs / 3600;
        let mins = (secs % 3600) / 60;
        let secs = secs % 60;

        if hours > 0 {
            format!("{}h {}m", hours, mins)
        } else if mins > 0 {
            format!("{}m {}s", mins, secs)
        } else {
            format!("{}s", secs)
        }
    }

}

// ignore code below
#[allow(dead_code)] // Will be used in future phases
impl TelegramClient {
    /// Poll for updates from Telegram (future use for receiving commands)
    pub async fn get_updates(&self, offset: Option<i64>) -> Result<Vec<Update>> {
        let url = format!("{}/getUpdates", self.base_url);

        let mut params = vec![("timeout", "30".to_string())];
        if let Some(offset) = offset {
            params.push(("offset", offset.to_string()));
        }

        let response = self
            .client
            .get(&url)
            .query(&params)
            .send()
            .await
            .context("Failed to get updates")?;

        let body: GetUpdatesResponse = response
            .json()
            .await
            .context("Failed to parse updates response")?;

        if !body.ok {
            anyhow::bail!("Failed to get updates");
        }

        Ok(body.result.unwrap_or_default())
    }
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct GetUpdatesResponse {
    ok: bool,
    result: Option<Vec<Update>>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
pub struct Update {
    pub update_id: i64,
    pub message: Option<Message>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
pub struct Message {
    pub message_id: i64,
    pub text: Option<String>,
    pub chat: Chat,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
pub struct Chat {
    pub id: i64,
}