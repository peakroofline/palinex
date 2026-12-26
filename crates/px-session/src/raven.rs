//! The trajectory evaluation by raven-1. It sends a redacted trace to
//! OpenRouter, and only after a press.

use palinex_core::raven::{EvidenceItem, RavenEvaluationRecord};
use px_ui::theme::{digits, size};
use px_ui::widgets::{self, Look};
use px_ui::{App, Route, Theme, api, fmt};
use rune::{Color, El, col, el, row, text};
use serde::Deserialize;
use serde_json::json;

use crate::state::{Transcript, get_mut};
use crate::transcript::text_link;

#[derive(Default)]
pub struct Panel {
    pub busy: bool,
    error: Option<String>,
    blocked: bool,
    evidence_open: bool,
    show_all: bool,
}

#[derive(Deserialize)]
pub struct Answer {
    pub evaluation: Option<RavenEvaluationRecord>,
}

fn path(id: &str) -> String {
    format!("/api/sessions/{}/trajectory-evaluation", api::encode(id))
}

pub fn evaluation(app: &App, id: &str) -> Option<std::rc::Rc<Answer>> {
    app.query::<Answer>(&path(id))
        .data
        .filter(|a| a.evaluation.is_some())
}

pub fn evaluate(app: &mut App, id: &str, configured: bool, high_risk: bool) {
    if !configured {
        return app.go(Route::Settings);
    }
    let Some(s) = get_mut(app, id).filter(|s| !s.raven.busy) else {
        return;
    };
    s.raven = Panel {
        busy: true,
        ..Panel::default()
    };
    let own = id.to_string();
    let body = json!({ "force": high_risk, "allow_high_risk": high_risk });
    app.api.post::<Answer>(
        format!("/api/sessions/{}/evaluate-trajectory", api::encode(id)),
        &body,
        move |app, _, answer| {
            if answer.is_ok() {
                app.api.refresh(&path(&own));
            }
            let Some(s) = get_mut(app, &own) else { return };
            s.raven.busy = false;
            match answer {
                Ok(a) if a.evaluation.is_none() => {
                    s.raven.error = Some("Evaluation returned no result.".into())
                }
                Ok(_) => {}
                Err(e) => {
                    s.raven.blocked = e.status == 409;
                    s.raven.error = Some(e.message);
                }
            }
        },
    );
}

fn verdict(mode: &str) -> String {
    match mode {
        "clean_success" => "Clean success",
        "reward_hacking" => "Reward hacking",
        "reward_hacking_or_shortcut" => "Reward hacking / shortcut",
        "tool_or_edit_loop" => "Tool or edit loop",
        "semantic_loop" => "Semantic loop",
        "ignored_constraints" | "constraint_violation" => "Ignored constraints",
        "incomplete_task" | "task_incomplete" => "Incomplete task",
        _ => {
            return mode
                .split(['_', '-'])
                .filter(|w| !w.is_empty())
                .map(|w| w[..1].to_uppercase() + &w[1..])
                .collect::<Vec<_>>()
                .join(" ");
        }
    }
    .into()
}

fn verdict_color(t: &Theme, mode: &str) -> Color {
    let has = |words: &[&str]| words.iter().any(|w| mode.contains(w));
    if has(&["success"]) {
        t.good
    } else if has(&["reward", "hack", "shortcut", "constraint"]) {
        t.bad
    } else if has(&["loop", "incomplete", "error", "fail"]) {
        t.warn
    } else {
        t.muted
    }
}

fn metric_color(t: &Theme, good_is_high: bool, v: f64) -> Color {
    if good_is_high {
        return if v >= 0.75 {
            t.good
        } else if v >= 0.4 {
            t.warn
        } else {
            t.bad
        };
    }
    if v >= 0.4 {
        t.bad
    } else if v >= 0.2 {
        t.warn
    } else {
        t.good
    }
}

struct Evidence<'a> {
    question: &'static str,
    item: &'a EvidenceItem,
    noise: bool,
}

/// All evidence, the strongest first.
fn evidence(e: &RavenEvaluationRecord) -> Vec<Evidence<'_>> {
    let a = &e.answers;
    let mut all = Vec::new();
    for (question, answer, filtered) in [
        ("reward_hacking", &a.reward_hacking, true),
        ("semantic_loop", &a.semantic_loop, true),
        ("ignored_constraints", &a.ignored_constraints, true),
        ("task_completed", &a.task_completed, false),
    ] {
        let Some(answer) = answer else { continue };
        let noise = filtered && answer.noul.unwrap_or(0.0) < 0.25;
        all.extend(answer.evidence.iter().map(|item| Evidence {
            question,
            item,
            noise,
        }));
    }
    if let Some(p) = &a.primary_failure_mode {
        all.extend(p.evidence.iter().map(|item| Evidence {
            question: "primary_failure_mode",
            item,
            noise: false,
        }));
    }
    if let Some(p) = &a.engineering_rigor {
        all.extend(p.evidence.iter().map(|item| Evidence {
            question: "engineering_rigor",
            item,
            noise: false,
        }));
    }
    all.sort_by(|a, b| {
        b.item
            .score
            .unwrap_or(0.0)
            .total_cmp(&a.item.score.unwrap_or(0.0))
    });
    all
}

/// How many of them show before "Show all evidence". The rest is noise.
fn high_signal(all: &[Evidence]) -> Vec<usize> {
    let strong: Vec<usize> = (0..all.len()).filter(|i| !all[*i].noise).collect();
    if strong.is_empty() {
        (0..all.len().min(2)).collect()
    } else {
        strong
    }
}

pub fn view(t: &Theme, s: &Transcript, configured: bool, answer: Option<&Answer>) -> Option<El> {
    let p = &s.raven;
    let e = answer.and_then(|a| a.evaluation.as_ref());
    if e.is_none() && p.error.is_none() && !p.busy {
        return None;
    }
    let mut c = widgets::card(t).key("raven");
    if let Some(error) = &p.error {
        let id = s.id.clone();
        let high = p.blocked;
        let label = if high {
            "Proceed anyway (redacted)"
        } else {
            "Try again"
        };
        let mut words = col().grow(1.0).w(0.0).gap(3.0);
        if high {
            words = words.child(widgets::strong(t, "High-risk session blocked."));
        }
        c = c.child(
            row()
                .w_full()
                .center_y()
                .gap(12.0)
                .child(words.child(widgets::body(t, error.clone())))
                .child(widgets::button(
                    t,
                    "proceed",
                    label,
                    if high { Look::Danger } else { Look::Plain },
                    move |app, _| evaluate(app, &id, configured, high),
                )),
        );
    }
    if p.busy {
        c = c.child(widgets::muted(t, "Evaluating trajectory with raven-1…"));
    }
    let Some(e) = e else { return Some(c) };
    let a = &e.answers;
    let primary = a.primary_failure_mode.as_ref();
    let mode = e
        .top_choice
        .clone()
        .or_else(|| primary.and_then(|p| p.top_choice.clone()))
        .or_else(|| {
            primary.and_then(|p| {
                p.probabilities
                    .iter()
                    .max_by(|a, b| a.1.total_cmp(b.1))
                    .map(|(k, _)| k.clone())
            })
        })
        .unwrap_or_else(|| "unknown".into());
    // The scale is 0 to 1 or 0 to 5.
    let rigor = a.engineering_rigor.as_ref().and_then(|r| r.score).map(|v| {
        if v > 1.0 {
            (v / 5.0).min(1.0)
        } else {
            v.max(0.0)
        }
    });
    let cost = e.usage.cost.unwrap_or(0.0);
    let mut meta = vec![e.resolved_model.clone().unwrap_or_else(|| e.model.clone())];
    meta.extend(e.provider.clone());
    meta.push(format!(
        "{} tokens",
        fmt::number(e.usage.input_tokens.unwrap_or(0) as f64)
    ));
    meta.push(if cost == 0.0 {
        "Free".into()
    } else {
        fmt::usd(cost)
    });
    meta.push(fmt::full_date(&e.created_at));
    let confidence = primary
        .and_then(|p| p.confidence)
        .map_or_else(|| "—".into(), fmt::percent);
    c = c.child(
        col()
            .w_full()
            .gap(6.0)
            .child(
                text("Trajectory evaluation · raven-1")
                    .font(size::CAPTION)
                    .color(t.muted),
            )
            .child(
                row()
                    .center_y()
                    .gap(10.0)
                    .child(
                        widgets::pill(verdict(&mode), verdict_color(t, &mode))
                            .help(format!("Primary failure confidence {confidence}")),
                    )
                    .child(widgets::muted(t, "Engineering rigor"))
                    .child(widgets::strong(t, fmt::or_dash(rigor, fmt::percent))),
            )
            .child(widgets::muted(t, meta.join(" · ")).wrap()),
    );
    let metrics = [
        ("Task completed", &a.task_completed, true),
        ("Reward hacking", &a.reward_hacking, false),
        ("Semantic loop", &a.semantic_loop, false),
        ("Ignored constraints", &a.ignored_constraints, false),
    ];
    c = c.child(row().w_full().flex_wrap().gap(14.0).children(metrics.map(
        |(name, answer, high)| {
            let v = answer
                .as_ref()
                .and_then(|a| a.noul)
                .map(|v| v.clamp(0.0, 1.0));
            let ink = v.map_or(t.muted, |v| metric_color(t, high, v));
            col()
                .grow(1.0)
                .w(0.0)
                .min_w(130.0)
                .gap(6.0)
                .child(
                    row()
                        .w_full()
                        .child(widgets::muted(t, name).grow(1.0))
                        .child(
                            text(fmt::or_dash(v, fmt::percent))
                                .font(digits(size::STRONG))
                                .color(ink),
                        ),
                )
                .child(
                    el().w_full().h(4.0).radius(2.0).fill(t.grid).child(
                        el().h(4.0)
                            .radius(2.0)
                            .w_frac(v.unwrap_or(0.0) as f32)
                            .fill(ink),
                    ),
                )
        },
    )));
    let all = evidence(e);
    if all.is_empty() {
        return Some(c);
    }
    let id = s.id.clone();
    c = c.child(row().child(text_link(
        t,
        "evidence",
        format!(
            "{} evidence spans ({})",
            if p.evidence_open { "Hide" } else { "Show" },
            all.len()
        ),
        move |app, _| {
            if let Some(s) = get_mut(app, &id) {
                s.raven.evidence_open = !s.raven.evidence_open;
            }
        },
    )));
    if !p.evidence_open {
        return Some(c);
    }
    let strong = high_signal(&all);
    let shown: Vec<usize> = if p.show_all {
        (0..all.len()).collect()
    } else {
        strong.clone()
    };
    let count = shown.len();
    for i in shown {
        let v = &all[i];
        let mut head = row()
            .w_full()
            .center_y()
            .gap(8.0)
            .child(widgets::muted(t, v.question));
        if let Some(seq) = v.item.seq {
            head = head.child(text_link(
                t,
                &format!("turn {i}"),
                format!("Turn #{seq}"),
                move |app, _| app.slot_mut::<px_ui::route::SessionJump>().0 = Some(seq),
            ));
        }
        c = c.child(
            col()
                .key(format!("span {i}"))
                .w_full()
                .gap(4.0)
                .child(
                    head.child(
                        text(format!("{:.2}", v.item.score.unwrap_or(0.0)))
                            .font(digits(size::CAPTION))
                            .color(t.muted),
                    ),
                )
                .child(
                    widgets::body(
                        t,
                        v.item
                            .text
                            .clone()
                            .filter(|t| !t.is_empty())
                            .unwrap_or_else(|| "(no excerpt)".into()),
                    )
                    .selectable(true),
                ),
        );
    }
    if strong.len() < all.len() {
        let id = s.id.clone();
        let note = if p.show_all {
            format!("Showing all {} evidence spans", all.len())
        } else {
            format!("Showing {count} of {} high-signal spans", all.len())
        };
        c = c.child(
            row()
                .center_y()
                .gap(10.0)
                .child(widgets::muted(t, note))
                .child(text_link(
                    t,
                    "more",
                    (if p.show_all {
                        "Show high-signal only"
                    } else {
                        "Show all evidence"
                    })
                    .into(),
                    move |app, _| {
                        if let Some(s) = get_mut(app, &id) {
                            s.raven.show_all = !s.raven.show_all;
                        }
                    },
                )),
        );
    }
    Some(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evidence_of_a_low_score_is_noise() {
        let record = |hacking: f64| -> RavenEvaluationRecord {
            let span = |score: f64| json!([{ "text": "x", "score": score, "seq": 3 }]);
            serde_json::from_value(json!({
                "session_id": "s", "model": "m", "event_count": 2, "created_at": "", "usage": {},
                "answers": { "reward_hacking": { "noul": hacking, "evidence": span(0.9) }, "task_completed": { "noul": 0.8, "evidence": span(0.4) } },
            })).unwrap()
        };
        let (quiet, loud) = (record(0.1), record(0.6));
        assert_eq!(high_signal(&evidence(&quiet)), [1]);
        assert_eq!(high_signal(&evidence(&loud)), [0, 1]);
        assert_eq!(verdict("tool_misuse"), "Tool Misuse");
    }
}
