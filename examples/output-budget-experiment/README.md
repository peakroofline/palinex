# Output-Budget Experiment (Offline Reproducibility Fixture)

This directory freezes the **Output-Budget Experiment** referenced in the main README so a judge can inspect the benchmark, experimental configuration, sanitized outcomes, and expected summary metrics without spending API credits.

## Observed Result

Frozen 8-task structured benchmark, Fireworks provider, `model: auto`, `attempts_per_task: 1`, `temperature: 0.0`, verifier version `v1`.

| Max Output Tokens | Evaluated Tasks | Evaluation Coverage | Truncation Errors |
| --- | --- | --- | --- |
| 512 | 2 / 8 | 25.0% | 6 |
| 2,048 | 7 / 8 | 87.5% | 1 |

- **Coverage delta:** 87.5% - 25.0% = **+62.5 percentage points**.
- **Truncation error reduction:** (6 - 1) / 6 = **83.3%** fewer truncation errors.

A response counts as **evaluated** when it reaches a deterministic verifier verdict (`passed` or `failed`). A provider response truncated with `finish_reason=length` is recorded as an `error` and does not count as evaluated. Evaluation coverage is `evaluated_tasks / total_tasks`.

This is a controlled experiment on a frozen suite. It is not a universal claim across all models, tasks, or providers.

## Files

| File | Purpose |
| --- | --- |
| `benchmark.json` | Valid Palinex portable benchmark import (`palinex-benchmark-v1`) with 8 deterministic structured tasks. Uses `json_compare`, `json_schema`, and `exact_match` verifiers only. |
| `experiment-config.json` | Frozen experimental identity configuration, including the 4-budget sweep (`512 / 1024 / 2048 / 4096`) and the primary comparison (`512` vs `2048`). |
| `results-sanitized.json` | Sanitized per-task outcome records for the 512 and 2,048 token budgets. Contains only synthetic task metadata and outcome fields. |
| `expected-verification.json` | Expected deterministic summary metrics for automated or manual verification. |

## Verify the Fixture Offline

No API key, network access, or Palinex build is required to inspect the fixture.

1. Parse the JSON files and confirm `benchmark.json` has 8 tasks and 8 matching hidden tests.
2. Check `results-sanitized.json`:
   - For `512`: 2 records have `evaluated: true` and 6 records have `finish_reason: "length"` with `truncated: true`.
   - For `2048`: 7 records have `evaluated: true` and 1 record has `finish_reason: "length"` with `truncated: true`.
3. Compute:
   - `evaluation_coverage_pct = evaluated_tasks / total_tasks * 100`
   - `coverage_delta_pp = coverage(2048) - coverage(512)`
   - `truncation_reduction_pct = (truncation(512) - truncation(2048)) / truncation(512) * 100`
4. Compare the computed values with `expected-verification.json`:
   - `512`: `evaluated_tasks = 2`, `total_tasks = 8`, `evaluation_coverage_pct = 25.0`, `truncation_errors = 6`
   - `2048`: `evaluated_tasks = 7`, `total_tasks = 8`, `evaluation_coverage_pct = 87.5`, `truncation_errors = 1`
   - `coverage_delta_pp = 62.5`
   - `truncation_reduction_pct = 83.3`

The tasks use only deterministic in-process verifiers, so their expected outputs can also be checked without executing generated code.

## Re-run Live in Palinex

To reproduce the sweep live with your own Fireworks key:

1. Set `FIREWORKS_API_KEY` and optionally `FIREWORKS_MODEL` (the experiment used `auto`).
2. Start Palinex with `palinex` and open `127.0.0.1:8472`.
3. In **Compare models → Task sets → New task set**, import `benchmark.json` using the JSON import format. The import runs the deterministic validation gate.
4. In **Compare models → Run a test**, run the imported task set with the Fireworks provider and `model: auto` at each output budget: `512`, `1024`, `2048`, and `4096`.
5. Keep `attempts_per_task = 1` and use the primary comparison `512` vs `2048` to verify the table above. `palinex doctor` also reports output-token truncation diagnostics and evaluation coverage from recorded Arena runs.

Live re-runs consume Fireworks API credits and may vary slightly with provider-side model routing, so the frozen sanitized outcomes remain the canonical reference for this fixture.
