//! Notification service for trade events
//!
//! Currently supports:
//! - Telegram notifications for buy/sell events
//!
//! Future planned features:
//! - Two-way communication (receive commands from Telegram)
//! - Multiple notification channels
//! - Notification queuing and persistence

mod telegram;
mod types;
mod service;

// Public API
pub use service::NotificationService;
pub use types::{
    BuyInfo,
    NotificationConfig,
    SellInfo,
    SellFailedInfo,
    TelegramConfig,
    TradeEvent,
    // Future use
    BotCommand,
    CommandResponse,
};