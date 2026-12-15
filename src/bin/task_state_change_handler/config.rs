use pbtb_rust::config::dynamodb::DynamoDBConfig;
use pbtb_rust::config::ecs::EcsConfig;
use pbtb_rust::config::s3::S3Config;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
pub struct TaskStateChangeConfig {
    pub ecs: EcsConfig,
    pub dynamodb: DynamoDBConfig,
    /// The bot-config bucket: the restart path reads the bot's config to pick
    /// the engine line it must relaunch on.
    pub s3: S3Config,
    #[serde(default)]
    pub notify: NotifyConfig,
}

#[derive(Debug, Default, Deserialize)]
pub struct NotifyConfig {
    /// SSM SecureString holding the telebot's token, used to tell a bot's owner
    /// that it stopped and was not relaunched. Empty sends no notifications.
    ///
    /// Env: APP__NOTIFY__TELEGRAM_TOKEN_PARAM.
    #[serde(default)]
    pub telegram_token_param: String,
    /// The account told when a task of an ECS service (the market recorder)
    /// stops. Empty sends none.
    ///
    /// Env: APP__NOTIFY__SERVICE_ALERT_USER_ID.
    #[serde(default)]
    pub service_alert_user_id: String,
}
