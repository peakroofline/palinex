//! Each page with data, with an empty database, and when a call fails.

use px_ui::Route;
use px_ui::route::{CompareTab, DoctorTab, WorkTab};

use super::{Data, Palinex};

struct Page {
    route: Route,
    /// The route that the page reads first.
    call: &'static str,
    /// Text of the synthetic data.
    data: &'static str,
    /// What the page says when there is nothing to show.
    empty: &'static str,
}

fn pages() -> Vec<Page> {
    let page = |route, call, data, empty| Page {
        route,
        call,
        data,
        empty,
    };
    vec![
        page(
            Route::Home,
            "GET /api/overview",
            "% of cost · ",
            "No agent history found yet",
        ),
        page(
            Route::Work {
                project: None,
                tab: WorkTab::Overview,
            },
            "GET /api/projects",
            "/seed/py-billing",
            "No projects indexed yet.",
        ),
        page(
            Route::Session("seed:claude_code:15".into()),
            "GET /api/sessions/seed",
            "update the error handling path without breaking existing callers",
            "Session not found",
        ),
        page(
            Route::Compare(CompareTab::Results),
            "GET /api/leaderboard",
            "Highest recorded pass rate",
            "No results for this choice yet",
        ),
        page(
            Route::Compare(CompareTab::Sets),
            "GET /api/benchmarks",
            "acme-api Session Regression Suite",
            "No task sets yet",
        ),
        page(
            Route::Compare(CompareTab::Replay),
            "GET /api/environments?",
            "Fix JWT leeway validation in billing auth",
            "No commits here yet",
        ),
        page(
            Route::Doctor(DoctorTab::Fixes),
            "GET /api/diagnostics",
            "Files read again and again · acme-api",
            "No repeated problems found",
        ),
        page(
            Route::Doctor(DoctorTab::Insights),
            "GET /api/insights",
            "sessions are unusually tool-intensive",
            "No patterns found",
        ),
        page(
            Route::Doctor(DoctorTab::Opportunities),
            "GET /api/opportunities",
            "cargo test ran ",
            "No opportunities found",
        ),
        page(
            Route::Trends,
            "GET /api/trends/facts",
            "Your main model, month by month",
            "No history yet",
        ),
        page(Route::Settings, "GET /api/status", "6 of 6 on", "0 of 0 on"),
    ]
}

/// Open the page from Work. In a window as high as this one, a debug check of
/// Rune stops the program when a session opens directly from Home.
fn visit(palinex: &mut Palinex, page: &Page) {
    palinex.go(Route::Work {
        project: None,
        tab: WorkTab::Overview,
    });
    palinex.go(page.route.clone());
}

#[test]
fn each_page_shows_its_data() {
    let mut palinex = Palinex::open(Data::Full);
    for page in pages() {
        visit(&mut palinex, &page);
        palinex.must_see(page.data);
        palinex.must_not_see(page.empty);
        palinex.must_not_see("Try again");
    }
}

#[test]
fn each_page_explains_an_empty_database() {
    let mut palinex = Palinex::open(Data::Empty);
    for page in pages() {
        visit(&mut palinex, &page);
        palinex.must_see(page.empty);
        palinex.must_not_see(page.data);
        let missing = matches!(page.route, Route::Session(_));
        assert_eq!(palinex.sees("Try again"), missing, "{}", page.empty);
    }
}

#[test]
fn each_page_shows_an_error_and_tries_again() {
    for page in pages() {
        let mut palinex = Palinex::open_with(Data::Full, |calls, _| {
            calls.fail(page.call, "The disk is full.")
        });
        visit(&mut palinex, &page);
        palinex.must_see("The disk is full.");
        palinex.must_not_see(page.data);
        palinex.must_not_see(page.empty);

        palinex.calls.work_again();
        // Two parts of a page can need the same call.
        while let Some(retry) = palinex.rt.find_all_by_role("button", "Try again").first() {
            let key = retry.key.clone().unwrap();
            palinex.rt.click(&key);
            palinex.wait_for("the answer", |p| {
                p.rt.find_all_by_role("button", "Try again")
                    .iter()
                    .all(|button| button.key.as_ref() != Some(&key))
            });
        }
        palinex.must_see(page.data);
        palinex.must_not_see("The disk is full.");
    }
}

const NO_AGENT: &str = "No coding agent was found.";

#[test]
fn a_test_says_why_it_cannot_list_the_agents() {
    let mut palinex = Palinex::open_with(Data::Full, |calls, _| {
        calls.fail("GET /api/arena/harnesses", "The disk is full.")
    });
    palinex.go(Route::Compare(CompareTab::Run));
    palinex.must_see("The disk is full.");
    palinex.must_not_see(NO_AGENT);

    // The agents answer again, and there is none.
    palinex.calls.work_again();
    palinex.click("button", "Try again");
    palinex.wait_for("the answer", |p| p.sees(NO_AGENT));
    palinex.must_not_see("The disk is full.");
}

#[test]
fn empty_results_have_no_note_about_a_ranking() {
    let mut palinex = Palinex::open(Data::Empty);
    palinex.go(Route::Compare(CompareTab::Results));
    palinex.must_see("No results for this choice yet");
    palinex.must_not_see("did not run the same tasks");
    palinex.must_not_see("Show details");
}

#[test]
fn a_test_without_an_agent_or_a_key_explains_what_to_do() {
    for data in [Data::Full, Data::Empty] {
        let mut palinex = Palinex::open(data);
        palinex.go(Route::Compare(CompareTab::Run));
        palinex.must_see("Quick Python tests");
        palinex.must_see(NO_AGENT);
        palinex.must_see("Choose an agent or connect a provider in step 2 first.");
        assert!(palinex.calls.sent("POST").is_empty());
    }
}

#[test]
fn a_filter_that_is_on_stays_in_sight_and_can_be_taken_away() {
    let mut palinex = Palinex::open(Data::Full);
    palinex.go(Route::Work {
        project: None,
        tab: WorkTab::Overview,
    });
    let on = "Filters, 1 on";
    let chip = "Remove filter: From 2026-01-31";
    palinex.click("button", "Filters");
    palinex.write("Sessions from date", "2026-01-31");
    palinex.wait_for("the search", |p| p.has("button", on));
    assert!(!palinex.has("button", chip));
    palinex.click("button", on);
    palinex.click("button", chip);
    palinex.wait_for("no filter", |p| p.has("button", "Filters"));
    assert!(!palinex.has("button", chip));
}
