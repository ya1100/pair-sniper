use serde::{Deserialize, Serialize};

/// Configuration for the notification service
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotificationConfig {
    pub telegram: TelegramConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelegramConfig {
    pub enabled: bool,
    pub bot_token: String,
    pub chat_id: String,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default = "default_retry_attempts")]
    pub retry_attempts: u32,
}

fn default_timeout_secs() -> u64 {
    10
}

fn default_retry_attempts() -> u32 {
    3
}

/// Trade events that trigger notifications
#[derive(Debug, Clone)]
pub enum TradeEvent {
    BuyExecuted(BuyInfo),
    SellCompleted(SellInfo),
    SellFailed(SellFailedInfo)
}

/// Information about a buy transaction
#[derive(Debug, Clone)]
pub struct BuyInfo {
    pub token_address: String,
    pub pair_address: String,
    pub amount_eth: f64,
    pub expected_tokens: Option<String>,
    pub gas_used_eth: Option<f64>,
    pub tx_hash: String,
    pub timestamp_ms: i64,
}

/// Information about a sell transaction
#[derive(Debug, Clone)]
pub struct SellInfo {
    pub token_address: String,
    pub pair_address: String,
    pub tokens_sold: String,
    pub eth_received: f64,
    pub profit_eth: f64,
    pub profit_percent: f64,
    pub hold_duration_secs: u64,
    pub tx_hash: String,
    pub timestamp_ms: i64,
}

// ============================================================================
// Future: Command handling for two-way communication
// ============================================================================

/// Commands that can be received from Telegram (future use)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[allow(dead_code)] // Will be used in future phases
pub enum BotCommand {
    /// Force sell a position
    Sell { token_address: String },
    /// Extend hold time for a position
    Hold { token_address: String, duration_mins: u32 },
    /// Get current positions status
    Status,
    /// Get bot configuration
    Config,
}

/// Response to bot commands (future use)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[allow(dead_code)] // Will be used in future phases
pub struct CommandResponse {
    pub success: bool,
    pub message: String,
}


// ADD THIS NEW STRUCT
/// Information about a failed sell
#[derive(Debug, Clone)]
pub struct SellFailedInfo {
    pub token_address: String,
    pub pair_address: String,
    pub retry_attempts: u32,
    pub last_error: String,
    pub tokens_amount: String,
    pub timestamp_ms: i64,
}