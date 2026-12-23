//! Convert an incompatible Responses window to a portable text boundary. The
//! issuer gets its own window, never the new submission. Only a failed issuer
//! can lead to a replay of the older, readable transcript on the target.
use super::{ChatRequest, QueryEngine};
use crate::{
    db::session_store::SessionDb,
    native_engine::{
        handoff_approval,
        provider_manager::ResolvedProvider,
        request_options::{HandoffFallback, RequestOptions},
        request_recording::CompactionRecord,
        token_counter::TokenCounter,
    },
    performance::{find_failure, ErrorClass},
    services::compaction::{self, native, GeneratedSummary, PortableSummary},
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};

const PORTABLE: &str = "Write a portable text handoff for a different model. Preserve the user's goal, constraints, decisions, changed files, verified results, failures and unfinished work. Do not expose private reasoning, credentials or opaque provider data. Do not call tools or continue the task.";

fn fallback_reason(error: &anyhow::Error) -> Option<HandoffFallback> {
    if error.is::<crate::native_engine::generation::HandoffWindowTooSmall>() {
        return Some(HandoffFallback::ContextLimit);
    }
    let failure = find_failure(error)?;
    Some(match failure.class() {
        ErrorClass::Authentication => HandoffFallback::Authentication,
        ErrorClass::RateLimit => HandoffFallback::Quota,
        ErrorClass::ContextLimit => HandoffFallback::ContextLimit,
        ErrorClass::Transient => HandoffFallback::Failed,
        ErrorClass::Permanent => match failure.status()? {
            400 | 404 | 405 | 422 => HandoffFallback::Unsupported,
            402 | 429 => HandoffFallback::Quota,
            _ => return None,
        },
    })
}

impl QueryEngine {
    pub(super) async fn recompact_foreign_native_boundary(
        &self,
        selected: &SessionDb,
        request: &mut ChatRequest,
    ) -> Result<Option<String>> {
        let Some((boundary, _, Some(window), _)) =
            selected.repository().latest_compact_content()?
        else {
            return Ok(None);
        };
        let target = {
            let pm = self.provider_manager.lock().await;
            if let Some(active) = pm.binding.resolve(None) {
                Some(active)
            } else if let Some(id) = request.provider_id.as_deref() {
                pm.resolve_selected(id, &request.model)
            } else {
                pm.resolve_provider(&request.model).await
            }
        }
        .with_context(|| format!("No provider found for model: {}", request.model))?;
        if window["compaction"] != true || !native::unusable(selected, &window, &target)? {
            return Ok(None);
        }

        let started = std::time::Instant::now();
        let format = &target.provider.api_format;
        let (fingerprint, count, before) = selected.read(|r| {
            r.handoff_cut(
                selected.id(),
                &boundary,
                request.assistant_message_id.as_deref(),
            )
        })?;
        let pending = request.messages.last().filter(|row| {
            row["role"] == "user"
                && row["provider_content"]["compaction"] != true
                && row["origin"] != "compaction_git"
                && row["origin"] != "compaction"
        });
        let mut options =
            RequestOptions::from_db(&self.db_manager, Some(selected.id()), "compaction")
                .compaction("auto");
        let mut record = if options.recording.is_some() {
            let (mut rows, _) =
                selected.read(|r| r.model_history_before(format, before.as_deref()))?;
            strip_provider_state(&mut rows);
            CompactionRecord::start_with_source(
                &mut options,
                "auto",
                "cross_model",
                &serde_json::to_string(&rows)?,
            )
        } else {
            None
        };
        let generated = self
            .portable_handoff(
                selected,
                &target,
                &target.model.id,
                &window,
                Some(&boundary),
                before.as_deref(),
                compaction::PROMPT,
                "",
                Some((request, pending)),
                options.clone(),
            )
            .await?;
        let new_boundary = selected
            .commit_cross_model_compaction(&fingerprint, before.as_deref(), &generated)
            .inspect_err(|_| options.handoff_failed())?;
        if let Some(record) = &mut record {
            record.finish(&generated, &new_boundary);
        }
        let mut report =
            compaction::CompactionResult::for_boundary(new_boundary, count, &generated);
        report.export(self.db_manager.data_dir(), selected.id());
        report.duration_ms = started.elapsed().as_millis() as u64;
        report.save_notice(&selected.repository());
        let (mut refreshed, current) = selected.read(|r| r.model_history(format))?;
        // Hosts can append the submission before calling the engine or supply
        // it only in memory. Never turn the former into a second user message.
        let mut replay = request.clone();
        replay.model = target.model.id.clone();
        replay.provider_id = Some(target.provider.id.clone());
        replay.context_boundary = current.clone();
        replay.messages = refreshed.clone();
        if let Some(sent) = pending {
            let persisted = before.is_some()
                && refreshed.last().is_some_and(|saved| {
                    saved["role"] == "user"
                        && sent.get("id").map_or_else(
                            || sent["content"] == saved["content"],
                            |id| id == &saved["id"],
                        )
                });
            if persisted {
                replay.messages.pop();
            } else {
                refreshed.push(sent.clone());
            }
        }
        request.messages = refreshed;
        request.context_boundary = current;
        report.measure(&generated, self.measure_replay(selected, replay).await);
        report.duration_ms = started.elapsed().as_millis() as u64;
        report.save_notice(&selected.repository());
        Ok(Some(report.notice().join("\n")))
    }

    /// Reserve room for the target's actual system/tool prefix and pending
    /// input, independently of the issuer's context and generation limits.
    async fn portable_budget(
        &self,
        shard: &SessionDb,
        target: &ResolvedProvider,
        model: &str,
        submission: Option<(&ChatRequest, Option<&Value>)>,
    ) -> Result<u32> {
        let mut replay = match submission {
            Some((request, _)) => request.clone(),
            None => Self::saved_request_template(shard, target, model)?.0,
        };
        replay.provider_id = Some(target.provider.id.clone());
        replay.model = model.to_owned();
        replay.context_boundary = None;
        replay.messages = vec![
            json!({"role":"user", "origin":"compaction", "content":compaction::SUMMARY_PREFIX}),
        ];
        if let Some((_, Some(input))) = submission {
            replay.messages.push(input.clone());
        }
        let window = target
            .model
            .context_window
            .unwrap_or_else(|| TokenCounter::get_model_context_limit(&target.model.id) as u32);
        let mut turn = self.prepare_replay(shard, replay).await?;
        turn.executor.apply_reasoning_prompt();
        // prepare_turn has already clamped the host's request to the target's
        // output limit. The raw request can ask for more than the model allows.
        let usage = turn.executor.retained_usage()?;
        // Media has an estimated cost but no exact input count. Include that
        // cost in planning without reporting it as measured usage.
        summary_budget(window, usage.text_subtotal(), usage.requested_output_budget)
    }

    pub(super) async fn portable_handoff(
        &self,
        shard: &SessionDb,
        target: &ResolvedProvider,
        model: &str,
        window: &Value,
        boundary: Option<&str>,
        before: Option<&str>,
        system: &str,
        instructions: &str,
        submission: Option<(&ChatRequest, Option<&Value>)>,
        mut options: RequestOptions,
    ) -> Result<GeneratedSummary> {
        let source_provider = window["provider"]
            .as_str()
            .context("Missing native provider")?;
        let source_model = window["model"].as_str().context("Missing native model")?;
        let source_boundary_id = boundary.context("Missing native boundary")?;
        options.set_handoff(source_provider, source_model, target, None);
        let result = async {
            let mut progress = crate::services::hook_progress::Running::start(
                shard.id(),
                options.handoff_progress("").as_deref(),
            );
            let cap = self
                .portable_budget(shard, target, model, submission)
                .await?;
            options.handoff_output_limit = Some(cap);
            // Never use an address from the transcript to construct a client.
            let source = self
                .provider_manager
                .lock()
                .await
                .resolve_selected(source_provider, source_model)
                .filter(|provider| native::matches_provider(window, provider));
            target.ensure_current()?;
            let system = format!("{system}\n\n{PORTABLE}");
            let attempt = if let Some(source) = source {
                let (mut history, current) =
                    shard.read(|r| r.model_history_before(&source.provider.api_format, before))?;
                ensure!(
                    current.as_deref() == boundary
                        && history.first().is_some_and(|row| {
                            // A saved native window may have a frozen projection
                            // for tool results, different from its archived bytes.
                            let replay = &row["provider_content"];
                            replay["compaction"] == true
                                && native::matches_provider(replay, &source)
                        }),
                    "Native window changed before model handoff"
                );
                compaction::replay_saved_microcompact(shard, boundary, &mut history)?;
                match self
                    .generate_replay_compaction(
                        shard.clone(),
                        source,
                        source_model,
                        &system,
                        instructions,
                        history,
                        current,
                        options.clone(),
                        false,
                    )
                    .await
                {
                    Ok(summary) => Ok(summary),
                    Err(error) => match fallback_reason(&error) {
                        Some(reason) => Err(reason),
                        None => return Err(error),
                    },
                }
            } else {
                Err(HandoffFallback::Unavailable)
            };
            let (mut generated, fallback) = match attempt {
                Ok(summary) => (summary, None),
                Err(reason) => {
                    options.set_handoff(source_provider, source_model, target, Some(reason));
                    drop(progress.take());
                    let _fallback = crate::services::hook_progress::Running::start(
                        shard.id(),
                        options.handoff_progress("").as_deref(),
                    );
                    let (mut rows, current) = shard
                        .read(|r| r.readable_history_before(&target.provider.api_format, before))?;
                    ensure!(
                        !rows.is_empty(),
                        "Cannot hand off an opaque window without readable history"
                    );
                    strip_provider_state(&mut rows);
                    if target.provider.id != source_provider
                        || window["base_url"] != target.provider.base_url.trim_end_matches('/')
                    {
                        handoff_approval::approve_handoff_fallback(
                            shard.id(),
                            &format!("{source_provider}/{source_model}"),
                            &format!("{}/{}", target.provider.id, target.model.id),
                            TokenCounter::estimate(&rows) as u64,
                            reason.as_str(),
                        )
                        .await?;
                    }
                    // A previous answer never authorizes a newly rebound endpoint.
                    target.ensure_current()?;
                    let summary = self
                        .generate_replay_compaction(
                            shard.clone(),
                            target.clone(),
                            model,
                            &system,
                            instructions,
                            rows,
                            current,
                            options.clone(),
                            false,
                        )
                        .await?;
                    (summary, Some(reason.as_str()))
                }
            };
            target.ensure_current()?;
            ensure!(
                generated.native.is_none()
                    && TokenCounter::estimate_text(&generated.text) <= u64::from(cap),
                "Model handoff summary exceeds target budget; original history retained"
            );
            let (input_tokens, output_tokens) = options.handoff_tokens();
            generated.input.handoff = Some(PortableSummary {
                source_provider: source_provider.to_owned(),
                source_model: source_model.to_owned(),
                source_boundary_id: source_boundary_id.to_owned(),
                target_provider: target.provider.id.clone(),
                target_model: target.model.id.clone(),
                fallback,
                input_tokens,
                output_tokens,
            });
            Ok(generated)
        }
        .await;
        result.inspect_err(|_| options.handoff_failed())
    }
}

fn summary_budget(window: u32, prefix: u64, output_limit: u64) -> Result<u32> {
    let reserve = output_limit.min(4096);
    let available = u64::from(window).saturating_sub(prefix + reserve + 1024);
    ensure!(
        available >= 512,
        "Model handoff: {window}-token target window has insufficient room for the summary \
         (estimated prefix and new input: {prefix}, output reserve: {reserve}, margin: 1024, \
         minimum summary: 512). Select a larger context window; original history retained"
    );
    Ok(available as u32)
}

fn strip_provider_state(rows: &mut [Value]) {
    for row in rows {
        if let Some(fields) = row.as_object_mut() {
            fields.remove("provider_content");
            fields.remove("reasoning_content");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::summary_budget;

    #[test]
    fn handoff_reserves_a_useful_reply_and_requires_the_entire_minimum_summary() {
        let prefix = 32_000 - 4096 - 1024 - 512;
        assert_eq!(summary_budget(32_000, prefix, 8192).unwrap(), 512);
        assert!(summary_budget(32_000, prefix + 1, 8192).is_err());
        assert_eq!(summary_budget(32_000, prefix, 1024).unwrap(), 3584);
    }
}
