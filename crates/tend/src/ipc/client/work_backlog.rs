use super::{Client, RuntimeError, PROTOCOL_VERSION};
use crate::work::{WorkEdit, WorkIdentity, WorkRecord, WorkStage};

/// One Work as `work_record_show` returns it: the record (absent for a Work
/// that only ever ran), its durable Run, and its result records.
#[derive(Debug, Clone)]
pub struct WorkShow {
    pub record: Option<WorkRecord>,
    pub run: Option<crate::pipeline_run::PipelineRun>,
    pub reviews: Vec<crate::review::ReviewItem>,
    pub reviews_more: bool,
    /// Set when the result records could not be read.
    pub reviews_error: Option<String>,
}

impl Client {
    /// Work records in backlog order. Requires `work_backlog_v1`.
    pub async fn work_backlog(
        &self,
        stage: Option<WorkStage>,
    ) -> Result<Vec<WorkRecord>, RuntimeError> {
        let req = serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "kind": "work_backlog",
            "stage": stage,
        });
        let response = self.call_checked(&req).await?;
        serde_json::from_value(response["work_records"].clone()).map_err(RuntimeError::Json)
    }

    /// Create or partially edit one Work record without launching it.
    pub async fn work_edit(
        &self,
        identity: &WorkIdentity,
        edit: &WorkEdit,
    ) -> Result<WorkRecord, RuntimeError> {
        let req = serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "kind": "work_edit",
            "identity": identity,
            "edit": edit,
        });
        let response = self.call_checked(&req).await?;
        serde_json::from_value(response["work_record"].clone()).map_err(RuntimeError::Json)
    }

    /// Store one fetched external reference on a Work record. Requires
    /// `work_external_v1`.
    /// Hold a task for Clean up (`work_hold_v1`); the hold's id.
    pub async fn work_hold(
        &self,
        identity: &WorkIdentity,
        accepted: &str,
        ttl: std::time::Duration,
    ) -> Result<String, RuntimeError> {
        let req = serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "kind": "work_hold",
            "identity": identity,
            "accepted": accepted,
            "ttl_secs": ttl.as_secs(),
        });
        let response = self.call_checked(&req).await?;
        response["work_hold"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| RuntimeError::Daemon("tendd granted no hold".into()))
    }

    /// Whether `hold_id` still holds the task.
    pub async fn work_hold_check(
        &self,
        identity: &WorkIdentity,
        hold_id: &str,
    ) -> Result<(), RuntimeError> {
        let req = serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "kind": "work_hold_check",
            "identity": identity,
            "hold_id": hold_id,
        });
        self.call_checked(&req).await.map(|_| ())
    }

    /// Release a hold [`Self::work_hold`] granted.
    pub async fn work_release(
        &self,
        identity: &WorkIdentity,
        hold_id: &str,
    ) -> Result<(), RuntimeError> {
        let req = serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "kind": "work_release",
            "identity": identity,
            "hold_id": hold_id,
        });
        self.call_checked(&req).await.map(|_| ())
    }

    pub async fn work_external_upsert(
        &self,
        identity: &WorkIdentity,
        item: &crate::work::ExternalItemRef,
    ) -> Result<WorkRecord, RuntimeError> {
        let req = serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "kind": "work_external_upsert",
            "identity": identity,
            "item": item,
        });
        let response = self.call_checked(&req).await?;
        serde_json::from_value(response["work_record"].clone()).map_err(RuntimeError::Json)
    }

    pub async fn work_record_show(
        &self,
        identity: &WorkIdentity,
    ) -> Result<WorkShow, RuntimeError> {
        self.work_record_show_newest(identity, None).await
    }

    pub async fn team_work_preview(
        &self,
        identity: &WorkIdentity,
    ) -> Result<Option<crate::team::share::WorkPreview>, RuntimeError> {
        let req = serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "kind": "work_record_show",
            "identity": identity,
            "team_publication": true,
        });
        optional(&self.call_checked(&req).await?, "team_work")
    }

    /// [`Self::work_record_show`] with only the newest `newest` result
    /// records (oldest first); `reviews_more` says older ones exist.
    pub async fn work_record_show_newest(
        &self,
        identity: &WorkIdentity,
        newest: Option<usize>,
    ) -> Result<WorkShow, RuntimeError> {
        let req = serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "kind": "work_record_show",
            "identity": identity,
            "newest": newest,
        });
        let response = self.call_checked(&req).await?;
        Ok(WorkShow {
            record: optional(&response, "work_record")?,
            run: optional(&response, "pipeline_run")?,
            reviews: optional(&response, "review_items")?.unwrap_or_default(),
            reviews_more: response["review_has_more"].as_bool().unwrap_or(false),
            reviews_error: response["error"].as_str().map(str::to_owned),
        })
    }
}

fn optional<T: serde::de::DeserializeOwned>(
    response: &serde_json::Value,
    name: &str,
) -> Result<Option<T>, RuntimeError> {
    let value = response[name].clone();
    if value.is_null() {
        Ok(None)
    } else {
        serde_json::from_value(value)
            .map(Some)
            .map_err(RuntimeError::Json)
    }
}
