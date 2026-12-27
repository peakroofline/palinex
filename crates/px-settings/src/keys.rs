//! Keys for Fireworks and OpenRouter. A typed key lives in its field until it
//! is saved; the server answers only with a masked key.

use px_ui::theme::{digits, size};
use px_ui::widgets::{self, Look};
use px_ui::{App, Theme, fmt};
use rune::{El, TextEdit, Tx, col, el, row, text};
use rune_kit::TextInput;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::{SettingsState, note, state, wrong};

const URL: &str = "https://openrouter.ai/api/v1";
const TRAJECTORY: &str = "langchain/raven-1:free";
const CHOICES: [(&str, &str); 2] = [
    (TRAJECTORY, "langchain/raven-1:free (Free · 5M ctx)"),
    ("langchain/raven-1", "langchain/raven-1 (Paid)"),
];

/// A field that shows the saved value until the user types.
#[derive(Default)]
struct Field(Option<TextEdit>);

impl Field {
    fn value(&self, saved: &str) -> String {
        self.0.as_ref().map_or(saved, |e| &e.text).trim().into()
    }
}

#[derive(Default)]
pub struct Fireworks {
    key: TextEdit,
    model: Field,
    busy: bool,
    error: String,
    notice: String,
}

#[derive(Default)]
pub struct OpenRouter {
    key: TextEdit,
    trajectory: Field,
    url: Field,
    chat: Field,
    saving: bool,
    testing: bool,
    clearing: bool,
    error: String,
    notice: String,
    test_error: String,
    test: Option<Test>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Saved {
    configured: bool,
    masked_key: Option<String>,
    source: Option<String>,
    config_path: Option<String>,
    model: Option<String>,
    base_url: String,
    trajectory_model: String,
    chat_model: Option<String>,
}

impl Saved {
    fn is_saved(&self) -> bool {
        self.source.as_deref() == Some("config")
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Test {
    ok: bool,
    error: Option<String>,
    models: i64,
    model: String,
    resolved_model: Option<String>,
    provider: Option<String>,
    latency_ms: Option<f64>,
    cost: Option<f64>,
    sample_reward_hacking_prob: Option<f64>,
}

const FIREWORKS: &str = "/api/settings/fireworks";
const OPENROUTER: &str = "/api/settings/openrouter";

fn field(t: &Theme, name: &str, input: TextInput) -> El {
    col()
        .grow(1.0)
        .flex_basis(230.0)
        .min_w(200.0)
        .max_w(560.0)
        .gap(5.0)
        .child(text(name.to_string()).font(size::SMALL).color(t.text_2))
        .child(input.label(name).width(None).build(&t.kit))
}

fn key_input(edit: &TextEdit, hint: &str) -> TextInput {
    TextInput::new(edit).secure().placeholder(hint)
}

/// `of` finds the field in the state.
fn open_input(
    f: &Field,
    saved: &str,
    hint: &str,
    of: fn(&mut SettingsState) -> &mut Field,
) -> TextInput {
    let start = saved.to_string();
    let shown;
    let edit = match &f.0 {
        Some(edit) => edit,
        None => {
            shown = TextEdit::new(saved);
            &shown
        }
    };
    TextInput::new(edit)
        .placeholder(hint)
        .on_edit(move |app: &mut App| {
            of(state(app))
                .0
                .get_or_insert_with(|| TextEdit::new(start.clone()))
        })
}

/// The main button is the one that saves what was typed.
fn save_look(key: &TextEdit) -> Look {
    if key.text.is_empty() {
        Look::Plain
    } else {
        Look::Main
    }
}

pub fn fireworks(t: &Theme, app: &App, s: &SettingsState) -> El {
    let (f, answer) = (&s.fireworks, app.query::<Saved>(FIREWORKS));
    let none = Saved::default();
    let saved = answer.data.as_deref().unwrap_or(&none);
    let pill = match &answer.data {
        None => widgets::pill("…", t.muted),
        Some(x) if !x.configured => widgets::pill("No key", t.muted),
        Some(x) => widgets::pill(
            if x.source.as_deref() == Some("env") {
                "Key from environment"
            } else {
                "Key saved"
            },
            t.good,
        ),
    };
    let model = if saved.configured {
        saved.model.as_deref().unwrap_or("")
    } else {
        ""
    };
    let mut buttons = row().gap(8.0).child(
        widgets::button(
            t,
            "save fireworks",
            if f.busy {
                "Checking…"
            } else {
                "Save and check"
            },
            save_look(&f.key),
            |app, _| save_fireworks(app),
        )
        .disabled(f.busy),
    );
    if saved.is_saved() {
        buttons = buttons.child(
            widgets::button(
                t,
                "clear fireworks",
                "Remove saved key",
                Look::Plain,
                |app, _| clear_fireworks(app),
            )
            .disabled(f.busy),
        );
    }
    let mut card = widgets::section(t, "Fireworks", Some(pill))
        .child(note(t, "Used to compare models, and by the optional cloud features that you start yourself. Everything else works without a key."));
    if let Some(e) = &answer.error {
        card = card.child(widgets::failed(t, e, FIREWORKS));
    }
    card = card
        .child(
            row()
                .w_full()
                .flex_wrap()
                .gaps(12.0, 14.0)
                .child(field(
                    t,
                    "API key",
                    key_input(&f.key, saved.masked_key.as_deref().unwrap_or("fw_…"))
                        .disabled(f.busy)
                        .on_edit(|app: &mut App| &mut state(app).fireworks.key)
                        .on_submit(|app: &mut App, _: &mut Tx| save_fireworks(app)),
                ))
                .child(field(
                    t,
                    "Default model",
                    open_input(&f.model, model, "auto", |s| &mut s.fireworks.model)
                        .disabled(f.busy),
                )),
        )
        .child(buttons);
    if !f.error.is_empty() {
        card = card.child(wrong(t, &f.error));
    }
    if !f.notice.is_empty() {
        card = card.child(note(t, f.notice.clone()).color(t.good).role("status"));
    }
    card.child(note(t, format!("auto is the Nexus router. The key is stored as plain text in {} and is sent only to Fireworks. A saved key wins over FIREWORKS_API_KEY.", saved.config_path.as_deref().unwrap_or("the config file"))))
}

/// `api_key` only when one was typed: without it the server keeps the old one.
fn with_key(mut body: Map<String, Value>, key: &TextEdit) -> Value {
    let key = key.text.trim();
    if !key.is_empty() {
        body.insert("api_key".into(), key.into());
    }
    Value::Object(body)
}

fn object(pairs: &[(&str, String)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone().into()))
        .collect()
}

/// Check first, so that a wrong key is never saved.
/// The user left the page: a typed key does not wait in memory. While a request
/// runs, its answer comes here again.
pub fn forget_keys(app: &mut App) {
    if app.route == px_ui::Route::Settings {
        return;
    }
    let s = state(app);
    if !s.fireworks.busy {
        s.fireworks = Default::default();
    }
    let o = &s.openrouter;
    if !(o.saving || o.testing || o.clearing) {
        s.openrouter = Default::default();
    }
}

fn save_fireworks(app: &mut App) {
    let f = &mut state(app).fireworks;
    if f.busy {
        return;
    }
    (f.busy, f.error, f.notice) = (true, String::new(), String::new());
    let body = with_key(Map::new(), &f.key);
    app.api
        .post::<Test>(format!("{FIREWORKS}/test"), &body, |app, _, answer| {
            let models = match answer {
                Ok(test) if test.ok => test.models,
                Ok(test) => {
                    return fireworks_failed(
                        app,
                        test.error
                            .unwrap_or("Fireworks did not accept this key.".into()),
                    );
                }
                Err(e) => {
                    return fireworks_failed(app, format!("Could not save the key: {}", e.message));
                }
            };
            let saved = app
                .query::<Saved>(FIREWORKS)
                .data
                .filter(|x| x.configured)
                .and_then(|x| x.model.clone())
                .unwrap_or_default();
            let f = &state(app).fireworks;
            // The field is locked while the check runs, so this is the checked key.
            let body = with_key(object(&[("model", f.model.value(&saved))]), &f.key);
            app.api
                .post::<Saved>(FIREWORKS, &body, move |app, _, answer| match answer {
                    Ok(_) => fireworks_done(
                        app,
                        format!("Connected. {} available.", fmt::count(models, "model")),
                    ),
                    Err(e) => {
                        fireworks_failed(app, format!("Could not save the key: {}", e.message))
                    }
                });
        });
}

fn clear_fireworks(app: &mut App) {
    let f = &mut state(app).fireworks;
    if f.busy {
        return;
    }
    (f.busy, f.error, f.notice) = (true, String::new(), String::new());
    app.api.post::<Saved>(
        FIREWORKS,
        &json!({ "clear_api_key": true, "model": "" }),
        |app, _, answer| match answer {
            Ok(_) => fireworks_done(app, "The saved key was removed.".into()),
            Err(e) => fireworks_failed(app, format!("Could not remove the key: {}", e.message)),
        },
    );
}

fn fireworks_failed(app: &mut App, error: String) {
    let f = &mut state(app).fireworks;
    (f.busy, f.error) = (false, error);
    forget_keys(app);
}

fn fireworks_done(app: &mut App, notice: String) {
    state(app).fireworks = Fireworks {
        notice,
        ..Default::default()
    };
    // Everything that runs a model shows if it can.
    app.api.refresh("/api/");
}

pub fn openrouter(t: &Theme, app: &App, s: &SettingsState) -> El {
    let (o, answer) = (&s.openrouter, app.query::<Saved>(OPENROUTER));
    let pill = match (&answer.data, &answer.error) {
        (None, Some(_)) => widgets::pill("Status unavailable", t.bad),
        (None, None) => widgets::pill("Loading…", t.muted),
        (Some(x), _) if !x.configured => widgets::pill("Not configured", t.muted),
        (Some(x), _) => widgets::pill(
            if matches!(x.source.as_deref(), Some("env" | "environment")) {
                "Configured (env)"
            } else {
                "Configured (config.toml)"
            },
            t.good,
        ),
    };
    let card = widgets::section(t, "OpenRouter", Some(pill));
    let saved = match (&answer.data, &answer.error) {
        (Some(x), _) => x,
        (None, Some(e)) => return card.child(widgets::failed(t, e, OPENROUTER)),
        (None, None) => return card.child(widgets::skeleton(t, 620.0, 220.0).key("loading")),
    };
    let busy = o.saving || o.testing || o.clearing;
    let hint = match &saved.masked_key {
        Some(key) if saved.configured => format!("Configured: {key}"),
        _ => "sk-or-v1-…".into(),
    };
    let picked = o.trajectory.value(&saved.trajectory_model);
    let chips = CHOICES.iter().map(|(id, label)| {
        let on = picked == *id;
        row()
            .key(format!("choice {id}"))
            .role("button")
            .label(*label)
            .focusable(true)
            .h(26.0)
            .px(9.0)
            .center()
            .radius(7.0)
            .border(1.0, if on { t.accent } else { t.border })
            .hover(t.hover)
            .on_press(move |app: &mut App, _: &mut Tx| {
                state(app).openrouter.trajectory = Field(Some(TextEdit::new(*id)))
            })
            .child(text(*label).font(size::CAPTION.mono()).color(if on {
                t.accent
            } else {
                t.text_2
            }))
    });
    let mut buttons = row()
        .w_full()
        .flex_wrap()
        .gaps(8.0, 8.0)
        .child(
            widgets::button(
                t,
                "save openrouter",
                if o.saving {
                    "Saving…"
                } else {
                    "Save settings"
                },
                save_look(&o.key),
                |app, _| save_openrouter(app, false),
            )
            .disabled(busy),
        )
        .child(
            widgets::button(
                t,
                "test openrouter",
                if o.testing {
                    "Testing…"
                } else {
                    "Test raven-1"
                },
                Look::Plain,
                |app, _| test_openrouter(app),
            )
            .disabled(busy),
        );
    if saved.is_saved() {
        buttons = buttons.child(
            widgets::button(
                t,
                "clear openrouter",
                if o.clearing {
                    "Clearing…"
                } else {
                    "Clear saved key"
                },
                Look::Plain,
                |app, _| save_openrouter(app, true),
            )
            .disabled(busy),
        );
    }
    let mut card = card
        .child(
            row()
                .w_full()
                .flex_wrap()
                .gaps(12.0, 14.0)
                .child(field(
                    t,
                    "OpenRouter API key",
                    key_input(&o.key, &hint)
                        .disabled(busy)
                        .on_edit(|app: &mut App| &mut state(app).openrouter.key),
                ))
                .child(field(
                    t,
                    "Trajectory model (Decisions API)",
                    open_input(&o.trajectory, &saved.trajectory_model, TRAJECTORY, |s| {
                        &mut s.openrouter.trajectory
                    }),
                ))
                .child(field(
                    t,
                    "Base URL",
                    open_input(&o.url, &saved.base_url, URL, |s| &mut s.openrouter.url),
                ))
                .child(field(
                    t,
                    "Chat / Arena model (optional)",
                    open_input(
                        &o.chat,
                        saved.chat_model.as_deref().unwrap_or(""),
                        "anthropic/claude-sonnet-5.5",
                        |s| &mut s.openrouter.chat,
                    ),
                )),
        )
        .child(
            row()
                .w_full()
                .flex_wrap()
                .gaps(6.0, 8.0)
                .center_y()
                .child(widgets::muted(t, "Quick select"))
                .children(chips),
        )
        .child(buttons);
    if !o.error.is_empty() {
        card = card.child(wrong(t, &o.error));
    }
    if !o.notice.is_empty() {
        card = card.child(note(t, o.notice.clone()).color(t.text_2).role("status"));
    }
    if !o.test_error.is_empty() {
        card = card.child(wrong(t, &o.test_error));
    }
    if let Some(test) = &o.test {
        card = card.child(result(t, test));
    }
    card.child(note(t, "Saved locally to your OS Palinex config file (never inside project repos). Redacted session traces are sent to OpenRouter only when you explicitly click Evaluate."))
        .children(saved.config_path.as_ref().map(|p| note(t, format!("Config file: {p}"))))
}

fn result(t: &Theme, x: &Test) -> El {
    let fact = |name: &'static str, value: String| {
        col()
            .gap(2.0)
            .child(text(name).font(size::CAPTION).color(t.muted))
            .child(text(value).font(digits(size::SMALL)).color(t.text))
    };
    let model = x.resolved_model.as_ref().unwrap_or(&x.model);
    let mut line = row()
        .w_full()
        .flex_wrap()
        .gaps(10.0, 22.0)
        .center_y()
        .child(widgets::pill(
            if x.ok { "Test passed" } else { "Test failed" },
            if x.ok { t.good } else { t.bad },
        ))
        .child(fact(
            "Model",
            if model.is_empty() {
                "—".into()
            } else {
                model.clone()
            },
        ));
    if let Some(provider) = &x.provider {
        line = line.child(fact("Provider", provider.clone()));
    }
    line.child(fact(
        "Latency",
        fmt::or_dash(x.latency_ms, |ms| format!("{} ms", fmt::number(ms))),
    ))
    .child(fact(
        "Cost",
        match x.cost {
            Some(c) if c != 0.0 => fmt::usd(c),
            _ => "Free".into(),
        },
    ))
    .child(fact(
        "Sample detection prob",
        fmt::or_dash(x.sample_reward_hacking_prob, fmt::percent),
    ))
    .child(el())
}

/// The settings as the fields show them, with the defaults for empty ones.
fn form(app: &mut App) -> Vec<(&'static str, String)> {
    let saved = app.query::<Saved>(OPENROUTER).data;
    let none = Saved::default();
    let saved = saved.as_deref().unwrap_or(&none);
    let o = &state(app).openrouter;
    let or = |value: String, default: &str| {
        if value.is_empty() {
            default.to_string()
        } else {
            value
        }
    };
    vec![
        ("base_url", or(o.url.value(&saved.base_url), URL)),
        (
            "trajectory_model",
            or(o.trajectory.value(&saved.trajectory_model), TRAJECTORY),
        ),
        (
            "chat_model",
            o.chat.value(saved.chat_model.as_deref().unwrap_or("")),
        ),
    ]
}

fn save_openrouter(app: &mut App, clear: bool) {
    let mut body = object(&form(app));
    let o = &mut state(app).openrouter;
    (o.error, o.notice) = (String::new(), String::new());
    if clear {
        o.clearing = true;
        body.insert("clear_api_key".into(), true.into());
    } else {
        o.saving = true;
    }
    let body = if clear {
        Value::Object(body)
    } else {
        with_key(body, &o.key)
    };
    app.api
        .post::<Saved>(OPENROUTER, &body, move |app, _, answer| {
            let o = &mut state(app).openrouter;
            (o.saving, o.clearing) = (false, false);
            match answer {
                Ok(saved) => {
                    let test = if clear { None } else { o.test.take() };
                    let notice = if clear {
                        "Saved OpenRouter API key cleared."
                    } else if saved.configured {
                        "OpenRouter settings saved."
                    } else {
                        "Settings saved. Add an API key to enable raven-1 evaluation."
                    };
                    *o = OpenRouter {
                        notice: notice.into(),
                        test,
                        ..Default::default()
                    };
                    app.api.refresh("/api/");
                }
                Err(e) => {
                    o.error = format!(
                        "Could not {}: {}",
                        if clear {
                            "clear OpenRouter key"
                        } else {
                            "save OpenRouter settings"
                        },
                        e.message
                    )
                }
            }
            forget_keys(app);
        });
}

fn test_openrouter(app: &mut App) {
    let body = object(&form(app)[..2]);
    let o = &mut state(app).openrouter;
    (o.testing, o.test, o.test_error) = (true, None, String::new());
    let body = with_key(body, &o.key);
    app.api
        .post::<Test>(format!("{OPENROUTER}/test"), &body, |app, _, answer| {
            let o = &mut state(app).openrouter;
            o.testing = false;
            match answer {
                Ok(test) => {
                    if !test.ok {
                        o.test_error = test
                            .error
                            .clone()
                            .unwrap_or("OpenRouter test failed.".into());
                    }
                    o.test = Some(test);
                }
                Err(e) => o.test_error = format!("OpenRouter test failed: {}", e.message),
            }
            forget_keys(app);
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_typed_key_does_not_outlive_the_page() {
        let mut app = App::new(px_ui::Api::waiting(), px_ui::Prefs::default(), None);
        let typed = |app: &mut App| {
            !state(app).fireworks.key.text.is_empty() || !state(app).openrouter.key.text.is_empty()
        };
        app.route = px_ui::Route::Settings;
        state(&mut app).fireworks.key = TextEdit::new("synthetic-1");
        state(&mut app).openrouter.key = TextEdit::new("synthetic-2");
        forget_keys(&mut app);
        assert!(typed(&mut app), "the user is still here");
        state(&mut app).fireworks.busy = true;
        app.route = px_ui::Route::Home;
        forget_keys(&mut app);
        assert!(typed(&mut app), "a request still needs it");
        fireworks_failed(&mut app, "no".into());
        assert!(!typed(&mut app));
    }

    #[test]
    fn a_key_is_sent_only_when_one_was_typed() {
        assert_eq!(
            with_key(object(&[("model", "auto".into())]), &TextEdit::new("  ")),
            json!({ "model": "auto" })
        );
        assert_eq!(
            with_key(Map::new(), &TextEdit::new(" typed\n")),
            json!({ "api_key": "typed" })
        );
    }

    #[test]
    fn a_field_shows_the_saved_value_until_the_user_types() {
        assert_eq!(Field(None).value("saved"), "saved");
        assert_eq!(Field(Some(TextEdit::new(""))).value("saved"), "");
    }
}
