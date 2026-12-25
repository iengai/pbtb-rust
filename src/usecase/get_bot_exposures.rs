use crate::domain::error::DomainError;
use crate::domain::exposure::{Exposure, ExposureRepository};
use std::collections::HashMap;
use std::sync::Arc;

/// What each of the caller's bots holds against its account, by bot id. Read
/// under the caller's own `user_id`, so another account's are simply not there.
pub struct GetBotExposuresUseCase {
    exposures: Arc<dyn ExposureRepository>,
}

impl GetBotExposuresUseCase {
    pub fn new(exposures: Arc<dyn ExposureRepository>) -> Self {
        Self { exposures }
    }

    pub async fn execute(&self, user_id: &str) -> Result<HashMap<String, Exposure>, DomainError> {
        self.exposures.get(user_id).await
    }
}
