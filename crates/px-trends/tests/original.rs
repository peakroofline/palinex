//! The page must say what the original trends.js says. `original.json` holds
//! its words for made-up facts; `original.js` writes it. `TRENDS_CASES` names
//! another file, to compare many more cases.

use chrono::DateTime;
use px_trends::model::*;
use px_trends::words::{brief, number, tokens};
use px_ui::WorkFilter;
use serde::Deserialize;

#[derive(Deserialize)]
struct File {
    facts: Facts,
    cases: Vec<Case>,
}
#[derive(Deserialize)]
struct Case {
    input: Input,
    texts: Vec<String>,
    tips: Vec<String>,
    links: Vec<String>,
    ribbons: Vec<f32>,
    shares: Vec<f32>,
    sparks: Vec<Vec<f32>>,
    eras: Vec<usize>,
    calendar: Month,
}
#[derive(Deserialize)]
struct Month {
    texts: Vec<String>,
    days: Vec<String>,
}
#[derive(Deserialize, Debug)]
struct Input {
    range: String,
    custom: Option<(String, String)>,
    vs: String,
    by: String,
    show: String,
    of: String,
    measure: String,
}

fn group(name: &str) -> Group {
    match name {
        "model" => Group::Model,
        "weights" => Group::Weights,
        _ => Group::Agent,
    }
}
fn clock(at: i64) -> String {
    DateTime::from_timestamp(at, 0)
        .unwrap()
        .format("%H:%M")
        .to_string()
}

/// Words that never change, which the view holds.
const FIXED: &str = "Tokens|Requests|Commits|Commits linked|Top agent|Top closed model|Top open model|None in this period.|last 12 months|by hour|Open in Work|Show all\
|Your main model, month by month|by tokens, with the next two below|by requests, with the next two below|How your usage moved|Agents|Models|Open or closed\
|Time with an agent at work|Long runs|See the numbers|When|Time with an agent|Then and now|Shipping, by commits|No commits found|·|Then|Now|Change|New since then\
|You stopped using|None|Which model runs in which agent|All|Closed|Open|Not known|What you shipped|commits by project|What agents changed|kind of file, by edits\
|Nothing in this period.|How agents work for you, model by model|your own requests, oldest model first|Agent and model|Time on one request, typical to long\
|Tool calls per request|Failed calls per 100|Compare models|.|How this is counted|0";

fn words(list: &[String]) -> Vec<String> {
    let fixed: Vec<&str> = FIXED.split('|').collect();
    list.iter()
        .map(|s| s.trim().to_string())
        .filter(|s| s.len() > 1 && !fixed.contains(&&**s))
        .filter(|s| !s.starts_with("Compare models inside"))
        .collect()
}

fn link(w: &WorkFilter) -> String {
    let parts: Vec<String> = [
        ("agent", &w.agent),
        ("model", &w.model),
        ("from", &w.from),
        ("to", &w.to),
    ]
    .iter()
    .filter_map(|(key, v)| v.as_ref().map(|v| format!("{key}={v}")))
    .collect();
    if parts.is_empty() {
        "#/work".into()
    } else {
        format!("#/work?{}", parts.join("&"))
    }
}

struct Said {
    texts: Vec<String>,
    tips: Vec<String>,
    links: Vec<String>,
    ribbons: Vec<f32>,
    shares: Vec<f32>,
}

fn said(p: &Page, measure: Measured, of: &str) -> Said {
    let amount = |v: f32| {
        if measure == Measured::Tokens {
            tokens(v.into())
        } else {
            number(v.into())
        }
    };
    let (mut texts, mut tips, mut links, mut shares) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    texts.extend(p.lead.iter().map(|piece| match piece {
        Piece::Text(s) | Piece::Name(_, _, s) => s.clone(),
    }));
    for card in p.cards.iter().flatten() {
        texts.extend([card.name.clone(), card.note.clone()]);
    }
    if let Some(b) = &p.bar {
        texts.push(b.name.clone());
        texts.extend(b.parts.clone());
        texts.push(b.used.clone());
        links.push(link(&b.work));
    }
    if let Some(e) = &p.eras {
        texts.extend(e.runs.iter().map(|r| r.short.clone()));
        texts.extend([
            e.months[0].name.clone(),
            e.months[e.months.len() - 1].name.clone(),
        ]);
        tips.extend(
            e.runs
                .iter()
                .filter(|r| r.model.is_some())
                .map(|r| format!("{}|{}", r.name, r.when)),
        );
        tips.extend(e.months.iter().filter(|m| !m.top.is_empty()).map(|m| {
            m.top.iter().fold(m.name.clone(), |out, (_, name, share)| {
                format!("{out}|{name}|{share}")
            })
        }));
    }
    let u = &p.usage;
    let sums: Vec<f32> = (0..u.labels.len())
        .map(|i| u.series.iter().map(|s| s.2[i]).sum())
        .collect();
    let mut strip = |s: &Strip, bars: &[f32], write: &dyn Fn(f32) -> String| {
        let top = bars.iter().copied().fold(0.0, f32::max);
        texts.extend([
            s.value.clone(),
            s.note.clone(),
            if top > 0.0 { write(top) } else { String::new() },
        ]);
    };
    let time = |v: f32| brief(v.into());
    let count = |v: f32| number(v.into());
    strip(&u.size, &sums, &amount);
    for (i, head) in u.heads.iter().enumerate() {
        tips.push(
            u.series
                .iter()
                .filter(|s| s.2[i] > 0.0)
                .fold(head.clone(), |out, s| {
                    format!("{out}|{}|{}", s.1, amount(s.2[i]))
                }),
        );
    }
    let mut small = |s: &Strip, write: &dyn Fn(f32) -> String| {
        strip(s, &s.bars, write);
        tips.extend(
            u.heads
                .iter()
                .zip(&s.bars)
                .map(|(head, v)| format!("{head}|{}", write(*v))),
        );
    };
    if let Some(work) = &u.work {
        small(work, &time);
    }
    small(&u.commits, &count);
    small(&u.long, &time);
    texts.extend(
        u.labels
            .iter()
            .step_by(u.labels.len().div_ceil(10))
            .cloned(),
    );
    texts.extend(u.series.iter().map(|s| s.1.clone()));
    texts.extend(u.table.iter().flatten().cloned());
    match &p.compared {
        Compared::Off => {}
        Compared::Thin(name) => texts.push(format!("Almost nothing was recorded then ({name}). Pick another time in the calendar at the top.")),
        Compared::Full { note, sides, lines, new, gone } => {
            texts.push(note.to_string());
            for s in &**sides {
                texts.extend([s.title.clone(), s.when.clone()]);
                tips.extend(s.mix.iter().map(|m| { let (name, share) = m.1.rsplit_once(' ').unwrap(); format!("{name}|{share}") }));
                texts.extend(s.agents.iter().flat_map(|w| [w.name.clone(), w.share.clone()]));
                texts.push(s.open.clone());
                texts.extend(s.models.iter().flat_map(|w| [w.name.clone(), w.share.clone()]));
                texts.extend(s.shipped.iter().flat_map(|w| [w.0.clone(), w.1.clone()]));
            }
            for l in lines {
                texts.extend([l.text.clone(), l.then.clone(), l.now.clone(), l.change.clone()]);
                shares.extend(l.bars.map(|b| b * 100.0));
            }
            texts.extend(new.iter().chain(gone).map(|c| c.1.clone()));
        }
    }
    let mut ribbons = Vec::new();
    if let Some(f) = &p.flow {
        for r in &f.ribbons {
            tips.push([&*r.title, &r.amount, &r.share].join("|"));
            ribbons.extend([
                r.left[0],
                r.right[0],
                r.right[0] + r.right[1],
                r.left[0] + r.left[1],
            ]);
        }
        texts.extend(
            f.models
                .iter()
                .flat_map(|n| [n.share.clone(), n.name.clone()]),
        );
        texts.extend(
            f.agents
                .iter()
                .flat_map(|n| [n.name.clone(), n.share.clone()]),
        );
        links.extend(
            f.models
                .iter()
                .chain(&f.agents)
                .filter_map(|n| n.work.as_ref().map(link)),
        );
    } else {
        texts.push(format!(
            "No {}models in this period.",
            if of == "all" {
                String::new()
            } else {
                format!("{of} ")
            }
        ));
    }
    links.extend(
        p.output
            .shipped
            .iter()
            .map(|s| format!("#/work?q={}", s.name)),
    );
    for list in [&p.output.shipped, &p.output.changed] {
        texts.extend(list.iter().flat_map(|s| [s.name.clone(), s.value.clone()]));
        shares.extend(list.iter().map(|s| s.part * 100.0));
        if std::ptr::eq(list, &p.output.shipped) {
            texts.extend(p.output.linked.clone());
        }
    }
    if p.models.is_empty() {
        texts.push(format!(
            "Not enough requests in this period. It needs {} for a model.",
            p.need
        ));
    }
    for m in &p.models {
        texts.extend([
            m.name.clone(),
            m.requests.clone(),
            m.time.clone(),
            m.calls.clone(),
            m.failed.clone(),
        ]);
        links.extend([link(&m.of_agent), link(&m.work)]);
    }
    Said {
        texts,
        tips,
        links,
        ribbons,
        shares,
    }
}

fn close(ours: &[f32], theirs: &[f32]) -> bool {
    ours.len() == theirs.len() && ours.iter().zip(theirs).all(|(a, b)| (a - b).abs() < 0.03)
}

#[test]
fn the_page_says_what_the_original_says() {
    let given = std::env::var("TRENDS_CASES")
        .ok()
        .map(|path| std::fs::read_to_string(path).unwrap());
    let file: File =
        serde_json::from_str(given.as_deref().unwrap_or(include_str!("original.json"))).unwrap();
    assert!(!file.cases.is_empty());
    let mut wrong = Vec::new();
    for case in &file.cases {
        let i = &case.input;
        let range = Range {
            kind: i.range.clone(),
            custom: i.custom.clone(),
        };
        let measure = if i.measure == "requests" {
            Measured::Requests
        } else {
            Measured::Tokens
        };
        let choice = Choice {
            vs: i.vs.clone(),
            by: group(&i.by),
            measure,
            show: i.show.split_once(':').map(|(g, id)| (group(g), id.into())),
            of: match &*i.of {
                "closed" => Of::Closed,
                "open" => Of::Open,
                _ => Of::All,
            },
        };
        let p = page(&file.facts, &range, &choice, clock);
        let ours = said(&p, measure, &i.of);
        let mut differ = |what: &str, a: String, b: String| {
            wrong.push(format!("{i:?}\n  {what}\n    ours   {a}\n    theirs {b}"))
        };
        let lists = [
            ("texts", words(&ours.texts), words(&case.texts)),
            ("tips", ours.tips, case.tips.clone()),
            ("links", ours.links, case.links.clone()),
        ];
        for (what, a, mut b) in lists {
            // The page writes the last lines and the axis itself.
            if what == "texts" {
                b.truncate(
                    b.iter()
                        .position(|s| s.starts_with("Tokens include cache"))
                        .unwrap_or(b.len()),
                );
            }
            if a != b {
                let at = a.iter().zip(&b).take_while(|(a, b)| a == b).count();
                let near = |l: &[String]| {
                    format!(
                        "{:?}",
                        &l[at.saturating_sub(1).min(l.len())..(at + 4).min(l.len())]
                    )
                };
                differ(what, near(&a), near(&b));
            }
        }
        if !close(&ours.ribbons, &case.ribbons) {
            differ(
                "ribbons",
                format!("{:?}", ours.ribbons),
                format!("{:?}", case.ribbons),
            );
        }
        if !close(&ours.shares, &case.shares) {
            differ(
                "shares",
                format!("{:?}", ours.shares),
                format!("{:?}", case.shares),
            );
        }
        let sparks: Vec<Vec<f32>> = p
            .cards
            .iter()
            .flatten()
            .map(|c| {
                let top = c.bars.iter().copied().fold(1.0, f32::max);
                c.bars.iter().map(|v| (v / top * 32.0).max(1.0)).collect()
            })
            .collect();
        if sparks.len() != case.sparks.len()
            || !sparks.iter().zip(&case.sparks).all(|(a, b)| close(a, b))
        {
            differ(
                "sparks",
                format!("{sparks:?}"),
                format!("{:?}", case.sparks),
            );
        }
        let eras: Vec<usize> = p
            .eras
            .iter()
            .flat_map(|e| e.runs.iter().map(|r| r.months))
            .collect();
        if eras != case.eras {
            differ("eras", format!("{eras:?}"), format!("{:?}", case.eras));
        }

        let month = calendar(&file.facts, &p.periods, calendar_start(&p.periods));
        let days: Vec<String> = month
            .days
            .iter()
            .map(|d| {
                let class = [d.then.then_some("then"), d.now.then_some("now")]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" ");
                let heat = (f64::from(d.heat) * 1000.0).round() / 1000.0;
                format!("{class}|{}|{}|{}|{}|{heat}", d.day, d.key, d.off, d.label)
            })
            .collect();
        if days != case.calendar.days {
            differ(
                "calendar",
                format!("{days:?}"),
                format!("{:?}", case.calendar.days),
            );
        }
        let (label, when) = compare_label(&p.periods, &i.vs);
        for text in [Some(label), when, Some(month.name)].into_iter().flatten() {
            if !case.calendar.texts.contains(&text) {
                differ("button", text, format!("{:?}", &case.calendar.texts[..3]));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} differences in {} cases\n{}",
        wrong.len(),
        file.cases.len(),
        wrong[..wrong.len().min(6)].join("\n")
    );
}
