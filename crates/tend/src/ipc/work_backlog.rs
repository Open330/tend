use super::{RequestBody, Response};
use crate::dashboard::work_store::SharedWorkStore;
use crate::pipeline_run::PipelineRunStore;
use crate::review::ReviewStore;

/// Serve `work_backlog`, `work_edit`, `work_record_show`, `work_hold` and
/// `work_release`.
#[allow(clippy::too_many_lines)] // one arm per request; each delegates
pub(super) async fn response(
    work_store: &SharedWorkStore,
    reviews: &ReviewStore,
    pipeline_runs: &PipelineRunStore,
    body: RequestBody,
    declarer: Option<crate::work_verify::Declarer>,
) -> (&'static str, Response) {
    match body {
        RequestBody::WorkBacklog { stage } => {
            let mut records = work_store.lock().await.records();
            if let Some(stage) = stage {
                records.retain(|record| record.metadata.stage == stage);
            }
            crate::work::sort_backlog(&mut records);
            (
                "work_backlog",
                Response {
                    work_records: Some(records),
                    ..Response::ok()
                },
            )
        }
        RequestBody::WorkEdit { identity, edit } => {
            let result = work_store
                .lock()
                .await
                .edit_as(identity, edit, declarer.as_ref())
                .await;
            (
                "work_edit",
                match result {
                    Ok(record) => Response {
                        work_record: Some(Box::new(record)),
                        ..Response::ok()
                    },
                    Err(error) => Response::err(error),
                },
            )
        }
        RequestBody::WorkRecordShow {
            identity,
            team_publication: true,
            ..
        } => (
            "work_record_show",
            team_preview(work_store, &identity).await,
        ),
        RequestBody::WorkRecordShow {
            identity, newest, ..
        } => {
            let record = work_store.lock().await.get(&identity);
            let run = pipeline_runs.get(&identity).await;
            let items = reviews
                .for_work(
                    identity.workspace_id.clone(),
                    identity.work_id.clone(),
                    newest.unwrap_or(crate::review::MAX_LIST_LIMIT),
                    newest.is_some(),
                )
                .await;
            if record.is_none() && run.is_none() && items.as_ref().is_ok_and(|p| p.items.is_empty())
            {
                return (
                    "work_record_show",
                    Response::err(format!("no Work record for {}", identity.key())),
                );
            }
            let mut response = Response::ok();
            response.work_record = record.map(Box::new);
            response.pipeline_run = run;
            match items {
                Ok(page) => {
                    response.review_items = Some(page.items);
                    response.review_has_more = Some(page.has_more);
                }
                // The record still reads without its result records.
                Err(error) => response.error = Some(format!("result records: {error}")),
            }
            ("work_record_show", response)
        }
        RequestBody::WorkExternalUpsert { identity, item } => {
            if let Err(error) =
                crate::work::validate_identity(&identity).and_then(|()| item.validate())
            {
                return ("work_external_upsert", Response::err(error));
            }
            let result = work_store
                .lock()
                .await
                .upsert_external_item(identity, item)
                .await;
            (
                "work_external_upsert",
                match result {
                    Ok(record) => Response {
                        work_record: Some(Box::new(record)),
                        ..Response::ok()
                    },
                    Err(error) => Response::err(format!("saving the Work record: {error}")),
                },
            )
        }
        RequestBody::WorkHold {
            identity,
            accepted,
            ttl_secs,
        } => (
            "work_hold",
            match hold(
                work_store,
                reviews,
                pipeline_runs,
                &identity,
                &accepted,
                ttl_secs,
            )
            .await
            {
                Ok(id) => Response {
                    work_hold: Some(id),
                    ..Response::ok()
                },
                Err(refusal) => Response::err(refusal),
            },
        ),
        RequestBody::WorkHoldCheck { identity, hold_id } => (
            "work_hold_check",
            // Renewed: a step that starts now has the whole window.
            if crate::work_hold::renew(&identity, &hold_id) {
                Response::ok()
            } else {
                Response::err("the Clean up hold was released or lapsed")
            },
        ),
        RequestBody::WorkRelease { identity, hold_id } => {
            crate::work_hold::release(&identity, &hold_id);
            ("work_release", Response::ok())
        }
        _ => ("work", Response::err("not a Work backlog request")),
    }
}

/// Check Clean up's fence and take the hold, with the Run and Work stores
/// held so neither a new Run nor a reopen lands between the two.
async fn hold(
    work_store: &SharedWorkStore,
    reviews: &ReviewStore,
    pipeline_runs: &PipelineRunStore,
    identity: &crate::work::WorkIdentity,
    accepted: &str,
    ttl_secs: u64,
) -> Result<String, String> {
    use crate::review::ReviewTarget;
    let runs = pipeline_runs.hold().await;
    let store = work_store.lock().await;
    let record = store
        .get(identity)
        .ok_or_else(|| format!("no Work record for {}", identity.key()))?;
    if record.metadata.stage != crate::work::WorkStage::Done {
        return Err("the task is not done".into());
    }
    // The run fence, then the result fence and the hold in one step under
    // the review store's lock (`take_hold_if_newest`), all while the Run
    // and Work stores are held.
    let newest = reviews
        .get(accepted.to_owned())
        .await
        .map_err(|error| error.to_string())?;
    let generation = match &newest.target {
        ReviewTarget::Work {
            pipeline_generation,
            ..
        } => *pipeline_generation,
        _ => None,
    };
    if let Some(current) = runs.generation(identity) {
        if generation != Some(current) {
            return Err("a newer run of the task started after the accepted result".into());
        }
    }
    let id = reviews
        .take_hold_if_newest(
            identity.clone(),
            accepted.to_owned(),
            std::time::Duration::from_secs(ttl_secs.max(1)),
        )
        .await
        .map_err(|error| error.to_string())??;
    drop(store);
    drop(runs);
    Ok(id)
}

async fn team_preview(
    work_store: &SharedWorkStore,
    identity: &crate::work::WorkIdentity,
) -> Response {
    let store = work_store.lock().await;
    let (Some(record), Some(path)) = (store.get(identity), store.team_instance_path()) else {
        return Response::err("team publication requires a persistent local Work record");
    };
    let result =
        tokio::task::spawn_blocking(move || crate::fleet::load_or_create_node_id(&path)).await;
    drop(store);
    let instance_id = match result {
        Ok(Ok(id)) => match uuid::Uuid::parse_str(id.as_str()) {
            Ok(id) => id,
            Err(error) => return Response::err(format!("invalid team instance ID: {error}")),
        },
        Ok(Err(error)) => return Response::err(format!("team instance ID: {error}")),
        Err(error) => return Response::err(format!("team instance store: {error}")),
    };
    let work = crate::team::share::WorkPreview {
        source: crate::team::share::WorkSource {
            instance_id,
            workspace_id: record.identity.workspace_id.clone(),
            work_id: record.identity.work_id.clone(),
            created_at: record.created_at,
        },
        fields: crate::team::share::ShareableWorkFields::from_local(&record, None),
    };
    Response {
        team_work: Some(Box::new(work)),
        ..Response::ok()
    }
}
