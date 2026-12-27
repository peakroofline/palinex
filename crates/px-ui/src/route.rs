//! Where the user is. The names follow the dashboard's `#/` addresses, so its
//! links and the deep links of the API still work.

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Route {
    Home,
    Work { project: Option<i64>, tab: WorkTab },
    Session(String),
    Compare(CompareTab),
    Doctor(DoctorTab),
    Trends,
    Settings,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WorkTab {
    #[default]
    Overview,
    Handoff,
    Context,
    Sessions,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CompareTab {
    #[default]
    Run,
    Results,
    Sets,
    Replay,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DoctorTab {
    #[default]
    Fixes,
    Insights,
    Opportunities,
}

/// What Work searches for and shows only. Work keeps its search state here, in
/// this slot, so other pages can open it with a search: `app.go_work(filter)`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkFilter {
    pub q: String,
    /// The source name of an agent, such as `claude_code`.
    pub agent: Option<String>,
    pub model: Option<String>,
    pub project: Option<i64>,
    /// `2026-12-20`
    pub from: Option<String>,
    pub to: Option<String>,
}

impl WorkFilter {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// "Make a task" on a session: the id of the session for the form that makes a
/// task set. A slot; Compare reads and clears it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewTask(pub Option<String>);

/// "Inspect environment": the project to show in Commit replay. A slot;
/// Compare reads and clears it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReplayProject(pub Option<i64>);

/// The `seq` of the event to show when a session opens. A slot; the transcript
/// reads and clears it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionJump(pub Option<i64>);

/// The items of the sidebar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Section {
    Home,
    Work,
    Compare,
    Doctor,
    Trends,
    Settings,
}

impl Route {
    pub fn section(&self) -> Section {
        match self {
            Route::Home => Section::Home,
            Route::Work { .. } | Route::Session(_) => Section::Work,
            Route::Compare(_) => Section::Compare,
            Route::Doctor(_) => Section::Doctor,
            Route::Trends => Section::Trends,
            Route::Settings => Section::Settings,
        }
    }

    pub fn project(id: i64) -> Route {
        Route::Work {
            project: Some(id),
            tab: WorkTab::Overview,
        }
    }

    /// From a dashboard address such as `#/work?project=3&tab=handoff`.
    pub fn parse(address: &str) -> Route {
        let raw = address.trim_start_matches('#').trim_start_matches('/');
        let (path, query) = raw.split_once('?').unwrap_or((raw, ""));
        let get = |name: &str| {
            query
                .split('&')
                .filter_map(|p| p.split_once('='))
                .find(|(k, _)| *k == name)
                .map(|(_, v)| v.to_string())
        };
        let project = || {
            get("id")
                .or_else(|| get("project"))
                .or_else(|| get("project_id"))
                .and_then(|v| v.parse().ok())
        };
        let mut segments = path.split('/').filter(|s| !s.is_empty());
        let first = segments.next().unwrap_or("");
        let second = segments.next();
        match first {
            "work" | "projects" | "optimizer" | "search" => {
                let tab = match get("tab").as_deref() {
                    _ if first == "optimizer" => WorkTab::Context,
                    Some("handoff") => WorkTab::Handoff,
                    Some("optimizer") => WorkTab::Context,
                    Some("sessions") => WorkTab::Sessions,
                    _ => WorkTab::Overview,
                };
                Route::Work {
                    project: project(),
                    tab,
                }
            }
            "sessions" => match second {
                Some(id) => Route::Session(decode(id)),
                None => {
                    let project: Option<i64> = project();
                    let tab = if project.is_some() {
                        WorkTab::Sessions
                    } else {
                        WorkTab::Overview
                    };
                    Route::Work { project, tab }
                }
            },
            "experiments" | "benchmarks" | "arena" | "leaderboard" | "environments" => {
                Route::Compare(match (first, get("tab").as_deref()) {
                    ("leaderboard", _) | (_, Some("leaderboard")) => CompareTab::Results,
                    ("environments", _) | (_, Some("environments")) => CompareTab::Replay,
                    ("benchmarks", tab) if tab != Some("runs") => CompareTab::Sets,
                    (_, Some("benchmarks")) => CompareTab::Sets,
                    _ => CompareTab::Run,
                })
            }
            "doctor" => Route::Doctor(DoctorTab::Fixes),
            "insights" => Route::Doctor(DoctorTab::Insights),
            "opportunities" => Route::Doctor(DoctorTab::Opportunities),
            "activity" => match (get("tab").as_deref(), get("kind").as_deref()) {
                (Some("insights"), Some("opportunities")) => {
                    Route::Doctor(DoctorTab::Opportunities)
                }
                (Some("insights"), _) => Route::Doctor(DoctorTab::Insights),
                (Some("sessions"), _) if second.is_some() => {
                    Route::Session(decode(second.unwrap_or("")))
                }
                _ => Route::Trends,
            },
            "trends" | "evolution" | "timeline" | "workload" | "attribution" => Route::Trends,
            "settings" | "sources" if get("tab").as_deref() == Some("diagnostics") => {
                Route::Doctor(DoctorTab::Fixes)
            }
            "settings" | "sources" => Route::Settings,
            _ => Route::Home,
        }
    }
}

fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(bytes.len()), 0);
    while i < bytes.len() {
        let hex = (bytes[i] == b'%')
            .then(|| text.get(i + 1..i + 3))
            .flatten()
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dashboard_addresses_lead_to_the_same_places() {
        let work = |project, tab| Route::Work { project, tab };
        for (address, route) in [
            ("", Route::Home),
            ("#/home", Route::Home),
            (
                "#/work?project=3&tab=handoff",
                work(Some(3), WorkTab::Handoff),
            ),
            ("#/projects?id=9", work(Some(9), WorkTab::Overview)),
            ("#/optimizer?project_id=2", work(Some(2), WorkTab::Context)),
            ("#/sessions?project=4", work(Some(4), WorkTab::Sessions)),
            ("#/sessions/a%3Ab?return=x", Route::Session("a:b".into())),
            ("#/experiments", Route::Compare(CompareTab::Run)),
            ("#/benchmarks", Route::Compare(CompareTab::Sets)),
            ("#/environments", Route::Compare(CompareTab::Replay)),
            (
                "#/activity?tab=insights&kind=opportunities",
                Route::Doctor(DoctorTab::Opportunities),
            ),
            ("#/activity", Route::Trends),
            (
                "#/settings?tab=diagnostics",
                Route::Doctor(DoctorTab::Fixes),
            ),
        ] {
            assert_eq!(Route::parse(address), route, "{address}");
        }
    }
}
