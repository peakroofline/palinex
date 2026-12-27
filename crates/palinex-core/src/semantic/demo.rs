use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};

use crate::inference::CancellationToken;

use super::config::SemanticConfig;
use super::cross_task::{aggregate_semantic_findings, get_semantic_findings, SemanticFinding};
use super::fixtures::synthetic_db;
use super::mock::{MockBackend, MockBehavior};
use super::pipeline::{
    outbound_preview_for_task, preview_analysis, run_analysis_job, AnalysisRequest, JobSummary,
    PreviewResponse, SelectionSpec,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyntheticDemoOutput {
    pub preview: PreviewResponse,
    pub job: JobSummary,
    pub findings: Vec<SemanticFinding>,
    pub example_outbound_preview: Option<serde_json::Value>,
    pub notes: Vec<String>,
}

/// Fully local synthetic demonstration path. Uses fabricated fixtures and the
/// mock inference backend; never calls Fireworks or reads user data.
pub async fn run_synthetic_demo() -> Result<SyntheticDemoOutput> {
    let conn = synthetic_db();
    let db = Arc::new(Mutex::new(conn));
    let mut config = SemanticConfig::default();
    config.inference.model = Some("mock-semantic-v1".to_string());
    config.inference.input_usd_per_million = Some(0.5);
    config.inference.output_usd_per_million = Some(2.0);
    config.inference.budget_usd = Some(10.0);
    config.inference.max_tokens = 400;

    let request = AnalysisRequest {
        selection: SelectionSpec::All,
        preview: true,
        max_tasks: None,
        force_reanalyze: false,
    };
    let preview = {
        let conn = db.lock().unwrap();
        preview_analysis(&conn, &request, &config)?
    };
    let mut run_request = request.clone();
    run_request.preview = false;
    let backend: Arc<dyn crate::inference::SemanticBackend> =
        Arc::new(MockBackend::new(MockBehavior::Valid));
    let job = run_analysis_job(
        db.clone(),
        backend,
        run_request,
        config.clone(),
        CancellationToken::new(),
    )
    .await?;
    let config_hash = config.config_hash();
    let findings = {
        let conn = db.lock().unwrap();
        let _ = aggregate_semantic_findings(&conn, &config_hash)?;
        get_semantic_findings(&conn, None, None, Some(&config_hash))?
    };
    let example_outbound_preview = {
        let conn = db.lock().unwrap();
        let first_key: Option<String> = conn
            .query_row(
                "SELECT task_key FROM tasks WHERE semantic_status='completed' ORDER BY id ASC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .ok();
        if let Some(key) = first_key {
            outbound_preview_for_task(&conn, &key, &config)?
                .map(|p| serde_json::to_value(p).unwrap_or_default())
        } else {
            None
        }
    };
    Ok(SyntheticDemoOutput {
        preview,
        job,
        findings,
        example_outbound_preview,
        notes: vec![
            "Synthetic fixture only; no real transcripts or external requests.".to_string(),
            "Mock backend responses are not evidence of real model quality.".to_string(),
        ],
    })
}
