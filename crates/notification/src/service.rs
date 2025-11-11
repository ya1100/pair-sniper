use anyhow::Result;
use std::sync::Arc;
use tracing::{error, info};

use crate::telegram::TelegramClient;
use crate::types::{NotificationConfig, TradeEvent};

#[derive(Clone)]
pub struct NotificationService {
    telegram: Option<Arc<TelegramClient>>,
}

impl NotificationService {
    /// Create a new notification service from configuration
    pub fn new(config: NotificationConfig) -> Result<Self> {
        let telegram = if config.telegram.enabled {
            Some(Arc::new(TelegramClient::new(config.telegram)?))
        } else {
            None
        };

        Ok(Self { telegram })
    }

    /// Send a notification for a trade event (async, non-blocking)
    pub fn notify(&self, event: TradeEvent) {
        let telegram = self.telegram.clone();

        // Spawn task to send notification without blocking
        tokio::spawn(async move {
            if let Some(client) = telegram {
                if let Err(e) = client.notify(event).await {
                    error!("Failed to send notification: {}", e);
                } else {
                    info!("Notification sent successfully");
                }
            }
        });
    }

    /// Send a notification and wait for result (for testing or critical notifications)
    pub async fn notify_sync(&self, event: TradeEvent) -> Result<()> {
        if let Some(client) = &self.telegram {
            client.notify(event).await?;
        }
        Ok(())
    }

    /// Check if notifications are enabled
    pub fn is_enabled(&self) -> bool {
        self.telegram.is_some()
    }
}