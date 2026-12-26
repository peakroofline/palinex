//! Token usage of Antigravity conversations.
//!
//! The readable transcripts carry few token counts. The exact ones are in one
//! SQLite database per conversation, as protobuf records without a published
//! schema. The field numbers, model names and merge rules here are ported from
//! T3 Code's reader (MIT, see NOTICE).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Result};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

use super::{open_external_sqlite_readonly, sqlite_fingerprint, table_exists, ParsedEvent};

/// Bump when the decoding changes, to drop cached results.
const CACHE_VERSION: i64 = 1;

/// One model request, after duplicates are merged.
#[derive(Debug, Clone, Default, PartialEq, Hash, Serialize, Deserialize)]
pub struct Request {
    pub time_ms: i64,
    pub model: String,
    pub input: i64,
    pub cache_read: i64,
    pub cache_write: i64,
    pub output: i64,
}

/// A request as one database row describes it. The same request can appear in
/// several rows, and in several databases when a conversation was continued.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Candidate {
    request: Request,
    model_id: u64,
    /// 4 is a concrete name, 1 a vague one, 0 none.
    model_quality: u8,
    /// 2 is the request's own time, 1 the conversation's, 0 the file's.
    time_quality: u8,
    keys: Vec<String>,
}

/// The requests of one conversation and the database they came from.
#[derive(Debug, Default)]
pub struct Conversation {
    pub database: PathBuf,
    pub requests: Vec<Request>,
}

impl Conversation {
    /// Changes when any request changes.
    pub fn digest(&self) -> i64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        self.requests.hash(&mut hasher);
        hasher.finish() as i64
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct DatabaseUsage {
    candidates: Vec<Candidate>,
    /// Model names by numeric id. `None` when rows disagree.
    models: Vec<(u64, Option<String>)>,
}

// ---- protobuf ----

enum Field<'a> {
    Number(u64),
    Bytes(&'a [u8]),
}

struct Message<'a>(Vec<(u64, Field<'a>)>);

fn varint(bytes: &[u8], offset: &mut usize) -> Result<u64> {
    let mut value = 0u64;
    for shift in (0..70).step_by(7) {
        let byte = *bytes.get(*offset).ok_or_else(|| anyhow!("cut varint"))?;
        *offset += 1;
        if shift == 63 && byte > 1 {
            break;
        }
        value |= u64::from(byte & 127) << shift;
        if byte < 128 {
            return Ok(value);
        }
    }
    Err(anyhow!("invalid varint"))
}

impl<'a> Message<'a> {
    fn parse(bytes: &'a [u8]) -> Result<Self> {
        let mut offset = 0;
        let mut fields = Vec::new();
        while offset < bytes.len() {
            let tag = varint(bytes, &mut offset)?;
            let number = tag >> 3;
            if number == 0 {
                return Err(anyhow!("invalid field"));
            }
            let length = match tag & 7 {
                0 => {
                    fields.push((number, Field::Number(varint(bytes, &mut offset)?)));
                    continue;
                }
                1 => 8,
                2 => usize::try_from(varint(bytes, &mut offset)?)?,
                5 => 4,
                _ => return Err(anyhow!("unsupported field type")),
            };
            let end = offset
                .checked_add(length)
                .filter(|end| *end <= bytes.len())
                .ok_or_else(|| anyhow!("cut field"))?;
            if tag & 7 == 2 {
                fields.push((number, Field::Bytes(&bytes[offset..end])));
            }
            offset = end;
        }
        Ok(Self(fields))
    }

    fn number(&self, key: u64) -> u64 {
        match self.0.iter().find(|(k, _)| *k == key) {
            // Larger values are not counts.
            Some((_, Field::Number(n))) if *n < 1 << 53 => *n,
            _ => 0,
        }
    }

    fn bytes(&self, key: u64) -> Option<&'a [u8]> {
        match self.0.iter().find(|(k, _)| *k == key) {
            Some((_, Field::Bytes(b))) => Some(b),
            _ => None,
        }
    }

    fn all_bytes(&self, key: u64) -> impl Iterator<Item = &'a [u8]> + '_ {
        self.0.iter().filter_map(move |(k, field)| match field {
            Field::Bytes(b) if *k == key => Some(*b),
            _ => None,
        })
    }

    fn nested(&self, key: u64) -> Result<Message<'a>> {
        Message::parse(self.bytes(key).unwrap_or_default())
    }

    fn text(&self, key: u64) -> &'a str {
        self.bytes(key)
            .and_then(|b| std::str::from_utf8(b).ok())
            .unwrap_or_default()
            .trim()
    }

    /// Seconds and nanoseconds, as milliseconds.
    fn time_ms(&self) -> Option<i64> {
        let seconds = self.number(1);
        (seconds > 0).then(|| (seconds * 1000 + self.number(2) / 1_000_000) as i64)
    }
}

// ---- model names ----

/// Names for records that have only a model id.
const MODEL_IDS: [(u64, &str); 56] = [
    (246, "gemini-2.5-pro"),
    (312, "gemini-2.5-flash"),
    (313, "gemini-2.5-flash-thinking"),
    (329, "gemini-2.5-flash-thinking"),
    (330, "gemini-2.5-flash-lite"),
    (281, "claude-sonnet-4"),
    (282, "claude-sonnet-4"),
    (290, "claude-opus-4"),
    (291, "claude-opus-4"),
    (333, "claude-sonnet-4-5"),
    (334, "claude-sonnet-4-5"),
    (340, "claude-haiku-4-5"),
    (341, "claude-haiku-4-5"),
    (342, "gpt-oss-120b-medium"),
    (1026, "claude-opus-4-6"),
    (1035, "claude-sonnet-4-6"),
    (1016, "gemini-3.1-pro"),
    (1036, "gemini-3.1-pro"),
    (1037, "gemini-3.1-pro"),
    (1018, "gemini-3-flash-preview"),
    (1084, "gemini-3-flash-preview"),
    (1047, "gemini-3-flash-preview"),
    (1020, "gemini-3.5-flash-medium"),
    (1021, "gemini-3.1-flash-image"),
    (1050, "gemini-3.1-flash-lite"),
    (1071, "gemini-3.6-flash-high"),
    (1072, "gemini-3.6-flash-medium"),
    (1073, "gemini-3.6-flash-low"),
    (1132, "gemini-3.5-flash-high"),
    (1133, "gemini-3.5-flash-high"),
    (1187, "gemini-3.5-flash-extra-low"),
    (1196, "gemini-3.6-flash"),
    (1266, "gemini-3.6-flash"),
    (1298, "gemini-3.7-flash-high"),
    (1299, "gemini-3.7-flash-medium"),
    (1300, "gemini-3.7-flash-low"),
    (1301, "gemini-3.7-flash-tiered"),
    (1318, "gemini-3.8-flash-high"),
    (1319, "gemini-3.8-flash-medium"),
    (1320, "gemini-3.8-flash-low"),
    (1322, "gemini-3.8-flash-tiered"),
    (1402, "claude-opus-5-5"),
    (1417, "gemini-4-argon"),
    (1418, "gemini-4-argon"),
    (1419, "gemini-4-argon"),
    (1427, "gemini-4-carbon"),
    (1437, "gemini-4-carbon"),
    (1525, "gemini-4-hydrogen"),
    (1526, "gemini-4-hydrogen"),
    (1527, "gemini-4-hydrogen"),
    (1532, "gemini-4-neon"),
    (1533, "gemini-4-neon"),
    (1537, "gemini-pro-orchestrator-neon"),
    (1667, "gemini-pro-orchestrator"),
    (1669, "gemini-4-hydrogen-orchestrator"),
    (1681, "gemini-pro-orchestrator-argon"),
];

fn is_flash_agent(model: &str) -> bool {
    [
        "gemini-3-flash-agent",
        "gemini-3-flash-agent-a",
        "gemini-3-flash-agent-b",
        "gemini-3-flash-a",
        "gemini-3-flash-b",
    ]
    .contains(&model)
}

/// The model whose price applies. Effort and routing variants cost the same as
/// the model they are based on.
pub fn rate_model(model: &str) -> &str {
    if is_flash_agent(model) {
        return "gemini-3.5-flash";
    }
    match model {
        "gemini-3.7-flash-safety-le" => return "gemini-3.7-flash",
        "gemini-pro-orchestrator-neon" => return "gemini-4-neon",
        "gemini-pro-orchestrator-argon" | "gemini-pro-orchestrator-g1-pro" => {
            return "gemini-4-argon"
        }
        "gemini-pro-orchestrator" => return "gemini-4-carbon",
        _ => {}
    }
    const VARIANTS: [&str; 12] = [
        "-extra-low",
        "-low",
        "-medium",
        "-high",
        "-tiered",
        "-control",
        "-thinking",
        "-agent",
        "-orchestrator",
        "-trial",
        "-n",
        "-r",
    ];
    let mut base = model;
    if model.starts_with("gemini-") && (model.ends_with("-b") || model.ends_with("-h")) {
        base = &model[..model.len() - 2];
    } else {
        // Names such as `gemini-4-hydrogen-tiered-high` have two.
        while let Some(shorter) = VARIANTS.iter().find_map(|v| base.strip_suffix(v)) {
            base = shorter;
        }
    }
    if base == "gemini-3-flash" {
        "gemini-3-flash-preview"
    } else {
        base
    }
}

/// "Claude Opus 5.5 (High)" to "claude-opus-5-5-high".
fn model_name(name: &str) -> String {
    let mut name = name.to_lowercase();
    if let Some((start, variant)) = name
        .strip_suffix(')')
        .and_then(|rest| rest.rsplit_once('('))
        .filter(|(_, variant)| !variant.contains(')'))
    {
        name = format!("{}-{variant}", start.trim_end());
    }
    let name = name.split_whitespace().collect::<Vec<_>>().join("-");
    if !name.starts_with("claude-") {
        return name;
    }
    let mut parts: Vec<&str> = name.split('-').collect();
    if parts.len() > 2
        && parts[1].starts_with(|c: char| c.is_ascii_digit())
        && ["sonnet", "opus", "haiku"].contains(&parts[2])
    {
        parts.swap(1, 2);
    }
    parts.join("-").replace('.', "-")
}

fn is_concrete(model: &str) -> bool {
    let digit_after = |prefix: &str| {
        model
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
    };
    (model.starts_with("gpt-")
        || ["gemini-", "claude-sonnet-", "claude-opus-", "claude-haiku-"]
            .into_iter()
            .any(digit_after))
        && !is_flash_agent(model)
}

type ModelNames = HashMap<u64, Option<String>>;

fn remember(models: &mut ModelNames, id: u64, model: Option<&str>) {
    let Some(known) = models.get_mut(&id) else {
        models.insert(id, model.map(str::to_string));
        return;
    };
    let same = match (known.as_deref(), model) {
        (Some(a), Some(b)) => rate_model(a) == rate_model(b),
        (a, b) => a == b,
    };
    if !same {
        *known = None;
    }
}

// ---- one database ----

struct Counts {
    model_id: u64,
    request: Request,
    keys: Vec<String>,
}

/// A row of `gen_metadata` (one generation) or `steps`.
struct Row {
    index: i64,
    model: String,
    model_id: u64,
    time_ms: Option<i64>,
    usages: Vec<Counts>,
}

fn read_counts(bytes: &[u8]) -> Result<Counts> {
    let usage = Message::parse(bytes)?;
    let count = |key: u64| usage.number(key) as i64;
    Ok(Counts {
        model_id: usage.number(1),
        request: Request {
            input: count(2),
            cache_read: count(5),
            cache_write: count(4),
            output: count(3).max(count(9) + count(10)),
            ..Default::default()
        },
        keys: [11, 12, 7]
            .into_iter()
            .filter(|key| !usage.text(*key).is_empty())
            .map(|key| format!("{key}:{}", usage.text(key)))
            .collect(),
    })
}

fn read_row(index: i64, bytes: &[u8], step: bool) -> Result<Row> {
    let root = Message::parse(bytes)?;
    let data = if step { root } else { root.nested(1)? };
    let nested_model = if step { Some(data.nested(24)?) } else { None };
    let model = nested_model.as_ref().unwrap_or(&data);
    let (usage_key, retry_key) = if step { (9, 28) } else { (4, 17) };

    let mut usages = Vec::new();
    if let Some(usage) = data.bytes(usage_key) {
        usages.push(read_counts(usage)?);
    }
    let own_id = usages.first().map_or(0, |u| u.model_id);
    for retry in data.all_bytes(retry_key) {
        if let Some(usage) = Message::parse(retry)?.bytes(2) {
            usages.push(read_counts(usage)?);
        }
    }
    let names = if step { [12, 8] } else { [19, 21] }.map(|key| model_name(model.text(key)));
    let chosen = names.iter().find(|name| is_concrete(name)).or_else(|| {
        names.iter().find(|name| {
            !name.is_empty() && !name.starts_with("model_") && !name.starts_with("model-")
        })
    });
    let id = model.number(if step { 1 } else { 3 });
    Ok(Row {
        index,
        model: chosen.cloned().unwrap_or_default(),
        model_id: if id > 0 { id } else { own_id },
        time_ms: if step {
            data.nested(8)?.time_ms().or(data.nested(1)?.time_ms())
        } else {
            data.nested(9)?.nested(4)?.time_ms()
        },
        usages,
    })
}

fn read_rows(db: &Connection, table: &str, column: &str, step: bool) -> Result<Vec<Row>> {
    if !table_exists(db, table)? {
        return Ok(Vec::new());
    }
    let mut stmt = db.prepare(&format!(
        "SELECT idx, {column} FROM {table} WHERE typeof({column}) = 'blob' ORDER BY idx, rowid"
    ))?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        // One damaged record must not hide the rest of the conversation.
        if let Ok(parsed) = read_row(row.get(0)?, row.get_ref(1)?.as_blob()?, step) {
            out.push(parsed);
        }
    }
    Ok(out)
}

fn read_database(path: &Path, session: &str, file_time_ms: i64) -> Result<DatabaseUsage> {
    let db = open_external_sqlite_readonly(path)?;
    let generations = read_rows(&db, "gen_metadata", "data", false)?;
    let steps = read_rows(&db, "steps", "metadata", true)?;
    let conversation_ms: Option<i64> = if table_exists(&db, "trajectory_metadata_blob")? {
        let mut stmt = db.prepare("SELECT data FROM trajectory_metadata_blob")?;
        let blobs = stmt
            .query_map([], |r| r.get::<_, Vec<u8>>(0))?
            .filter_map(|blob| blob.ok())
            .collect::<Vec<_>>();
        blobs
            .iter()
            .find_map(|blob| Message::parse(blob).ok()?.nested(2).ok()?.time_ms())
    } else {
        None
    };

    let mut models = ModelNames::new();
    for row in generations.iter().chain(&steps) {
        if row.model_id > 0 && is_concrete(&row.model) {
            remember(&mut models, row.model_id, Some(&row.model));
        }
    }
    let by_index: HashMap<i64, &Row> = generations.iter().map(|row| (row.index, row)).collect();
    let mut candidates = Vec::new();
    for (source, rows) in [("step", &steps), ("generation", &generations)] {
        for (position, row) in rows.iter().enumerate() {
            for (nth, usage) in row.usages.iter().enumerate() {
                let counts = &usage.request;
                if counts.input + counts.cache_read + counts.cache_write + counts.output == 0 {
                    continue;
                }
                let model_id = if usage.model_id > 0 {
                    usage.model_id
                } else {
                    row.model_id
                };
                // A retry can run on another model than the row it belongs to.
                let matches = |r: &Row| model_id == 0 || r.model_id == model_id;
                let model = if matches(row) && !row.model.is_empty() {
                    row.model.clone()
                } else {
                    by_index
                        .get(&row.index)
                        .filter(|r| source == "step" && matches(r))
                        .map(|r| r.model.clone())
                        .unwrap_or_default()
                };
                let keys = if usage.keys.is_empty() {
                    vec![format!("{session}:{source}:{position}:{nth}")]
                } else {
                    usage.keys.clone()
                };
                candidates.push(Candidate {
                    model_id,
                    model_quality: match model.as_str() {
                        "" => 0,
                        name if is_concrete(name) => 4,
                        _ => 1,
                    },
                    time_quality: match (row.time_ms, conversation_ms) {
                        (Some(_), _) => 2,
                        (None, Some(_)) => 1,
                        (None, None) => 0,
                    },
                    keys,
                    request: Request {
                        time_ms: row.time_ms.or(conversation_ms).unwrap_or(file_time_ms),
                        model,
                        ..counts.clone()
                    },
                });
            }
        }
    }
    Ok(DatabaseUsage {
        candidates,
        models: models.into_iter().collect(),
    })
}

// ---- all databases ----

fn session_name(database: &Path) -> String {
    let stem = database.file_stem().unwrap_or_default();
    stem.to_string_lossy().into_owned()
}

struct Group {
    parent: usize,
    owner: usize,
    session: usize,
    model_quality: u8,
    time_quality: u8,
    request: Request,
}

fn root(groups: &mut [Group], mut index: usize) -> usize {
    while groups[index].parent != index {
        groups[index].parent = groups[groups[index].parent].parent;
        index = groups[index].parent;
    }
    index
}

/// Join two groups that share a key and return the one that stays.
fn join(groups: &mut [Group], a: usize, b: usize) -> usize {
    // The one read first keeps the request.
    let (keep, drop) = if groups[a].owner < groups[b].owner {
        (a, b)
    } else {
        (b, a)
    };
    groups[drop].parent = keep;
    let from = groups[drop].request.clone();
    let (model_quality, time_quality) = (groups[drop].model_quality, groups[drop].time_quality);
    let into = &mut groups[keep];
    if model_quality > into.model_quality {
        into.request.model = from.model;
        into.model_quality = model_quality;
    }
    if time_quality > into.time_quality
        || (time_quality == into.time_quality && from.time_ms < into.request.time_ms)
    {
        into.request.time_ms = from.time_ms;
        into.time_quality = time_quality;
    }
    let request = &mut into.request;
    request.input = request.input.max(from.input);
    request.cache_read = request.cache_read.max(from.cache_read);
    request.cache_write = request.cache_write.max(from.cache_write);
    request.output = request.output.max(from.output);
    keep
}

fn resolve_model(candidate: &Candidate, models: &ModelNames) -> (String, u8) {
    let own = &candidate.request.model;
    let learned = models.get(&candidate.model_id);
    let built_in = MODEL_IDS
        .iter()
        .find(|(id, _)| *id == candidate.model_id)
        .filter(|_| learned != Some(&None));
    if candidate.model_quality == 4 {
        (own.clone(), 4)
    } else if let Some(Some(name)) = learned {
        (name.clone(), 3)
    } else if let Some((_, name)) = built_in {
        (name.to_string(), 2)
    } else if !own.is_empty() {
        (own.clone(), candidate.model_quality)
    } else if candidate.model_id > 0 {
        (format!("antigravity-model-{}", candidate.model_id), 0)
    } else {
        ("antigravity-unknown".to_string(), 0)
    }
}

/// Merge everything known about each request, across conversations: a
/// continued conversation repeats the requests of the one it came from.
fn merge(databases: &[(PathBuf, DatabaseUsage)]) -> HashMap<String, Conversation> {
    let mut models = ModelNames::new();
    for (_, usage) in databases {
        for (id, model) in &usage.models {
            remember(&mut models, *id, model.as_deref());
        }
    }
    let mut groups: Vec<Group> = Vec::new();
    let mut by_key: HashMap<&str, usize> = HashMap::new();
    for (session, (_, usage)) in databases.iter().enumerate() {
        for candidate in &usage.candidates {
            let (model, model_quality) = resolve_model(candidate, &models);
            let mut index = groups.len();
            groups.push(Group {
                parent: index,
                owner: index,
                session,
                model_quality,
                time_quality: candidate.time_quality,
                request: Request {
                    model,
                    ..candidate.request.clone()
                },
            });
            for key in &candidate.keys {
                if let Some(known) = by_key.insert(key, index) {
                    let other = root(&mut groups, known);
                    if other != index {
                        index = join(&mut groups, other, index);
                    }
                }
            }
        }
    }
    // A conversation whose requests all belong to another one is listed empty,
    // so that its transcript does not count them again.
    let mut sessions: HashMap<String, Conversation> = HashMap::new();
    for (database, _) in databases {
        sessions
            .entry(session_name(database))
            .or_default()
            .database
            .clone_from(database);
    }
    for (index, group) in groups.into_iter().enumerate() {
        if group.parent == index {
            let database = &databases[group.session].0;
            let conversation = sessions.entry(session_name(database)).or_default();
            conversation.database.clone_from(database);
            conversation.requests.push(group.request);
        }
    }
    for conversation in sessions.values_mut() {
        conversation.requests.sort_by_key(|r| r.time_ms);
    }
    sessions
}

/// Requests per conversation, from every database under `apps`
/// (`~/.gemini/antigravity`, `~/.gemini/antigravity-cli` and so on).
/// Unchanged databases are not decoded again, and the usage of deleted ones is
/// kept.
pub fn read_all(
    conn: &Connection,
    apps: &[PathBuf],
    errors: &mut Vec<String>,
) -> Result<HashMap<String, Conversation>> {
    let mut paths: Vec<PathBuf> = Vec::new();
    for app in apps {
        paths.extend(
            WalkDir::new(app.join("conversations"))
                .sort_by_file_name()
                .into_iter()
                .filter_map(|e| e.ok())
                .filter(|e| e.file_type().is_file())
                .map(|e| e.into_path())
                .filter(|path| path.extension().is_some_and(|e| e == "db")),
        );
    }
    let mut cache = load_cache(conn)?;
    let mut databases = Vec::new();
    for path in paths {
        let (size, mtime) = sqlite_fingerprint(&path);
        let stamp = format!("{CACHE_VERSION}:{size}:{mtime}");
        let usage = match cache.remove(&path) {
            Some((cached, usage)) if cached == stamp => usage,
            _ => {
                let read = read_database(&path, &session_name(&path), mtime * 1000);
                // Remember a damaged file too, or every scan reads it again.
                let usage = read.unwrap_or_else(|e| {
                    errors.push(format!("{}: {e}", path.display()));
                    DatabaseUsage::default()
                });
                store(conn, &path, &stamp, &usage)?;
                usage
            }
        };
        databases.push((path, usage));
    }

    // What is left in the cache belongs to databases that were deleted.
    let mut deleted: Vec<_> = cache.into_iter().map(|(p, (_, u))| (p, u)).collect();
    deleted.sort_by(|a, b| a.0.cmp(&b.0));
    databases.extend(deleted);
    Ok(merge(&databases))
}

fn store(conn: &Connection, path: &Path, stamp: &str, usage: &DatabaseUsage) -> Result<()> {
    let data = zstd::encode_all(&serde_json::to_vec(usage)?[..], 3)?;
    conn.execute(
        "INSERT OR REPLACE INTO usage_cache (file_path, stamp, data) VALUES (?1, ?2, ?3)",
        params![path.to_string_lossy(), stamp, data],
    )?;
    Ok(())
}

fn load_cache(conn: &Connection) -> Result<HashMap<PathBuf, (String, DatabaseUsage)>> {
    let mut stmt = conn.prepare("SELECT file_path, stamp, data FROM usage_cache")?;
    let mut rows = stmt.query([])?;
    let mut cache = HashMap::new();
    while let Some(r) = rows.next()? {
        let usage = zstd::decode_all(r.get_ref(2)?.as_blob()?)
            .ok()
            .and_then(|json| serde_json::from_slice(&json).ok());
        if let Some(usage) = usage {
            cache.insert(PathBuf::from(r.get::<_, String>(0)?), (r.get(1)?, usage));
        }
    }
    Ok(cache)
}

/// Put the requests of a conversation on its messages. A request without a
/// message of its own gets a hidden `usage` event at its time.
pub fn attach(events: Vec<ParsedEvent>, requests: &[Request]) -> Vec<ParsedEvent> {
    /// A reply is written at most this long after its request is recorded.
    const MAX_DELAY_MS: i64 = 10 * 60 * 1000;
    let time_of = |event: &ParsedEvent| {
        event
            .timestamp
            .as_deref()
            .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
            .map(|t| t.timestamp_millis())
    };
    let mut requests = requests.iter().peekable();
    let mut out: Vec<ParsedEvent> = Vec::with_capacity(events.len());
    let mut model: Option<String> = None;
    for mut event in events {
        event.input_tokens = 0;
        event.output_tokens = 0;
        event.cache_read_tokens = 0;
        event.cache_write_tokens = 0;
        // Thinking comes with the reply after it, which takes the usage.
        let thinking = event.event_type == "thinking";
        if let Some(time) = time_of(&event).filter(|_| !thinking) {
            let reply = event.role == "assistant" && event.event_type == "message";
            // Transcript times have whole seconds.
            while let Some(request) = requests.next_if(|r| r.time_ms < time + 1000) {
                let last = requests.peek().is_none_or(|r| r.time_ms >= time + 1000);
                model = Some(request.model.clone());
                if reply && last && time - request.time_ms < MAX_DELAY_MS {
                    apply(&mut event, request);
                } else {
                    out.push(usage_event(request));
                }
            }
        }
        if let Some(model) = model.as_ref().filter(|_| event.role == "assistant") {
            set_model(&mut event, model);
        }
        out.push(event);
    }
    out.extend(requests.map(usage_event));
    for (index, event) in out.iter_mut().enumerate() {
        event.seq = index as i64 + 1;
    }
    out
}

fn apply(event: &mut ParsedEvent, request: &Request) {
    event.input_tokens = request.input;
    event.output_tokens = request.output;
    event.cache_read_tokens = request.cache_read;
    event.cache_write_tokens = request.cache_write;
    set_model(event, &request.model);
}

pub fn set_model(event: &mut ParsedEvent, model: &str) {
    let rate = rate_model(model);
    event.rate_model = (rate != model).then(|| rate.to_string());
    event.model = Some(model.to_string());
}

fn usage_event(request: &Request) -> ParsedEvent {
    let mut event = ParsedEvent::new(0, "assistant", "usage", "");
    event.timestamp = chrono::DateTime::from_timestamp_millis(request.time_ms)
        .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
    apply(&mut event, request);
    event
}

#[cfg(test)]
mod tests {
    use super::*;

    fn number(key: u64, mut value: u64) -> Vec<u8> {
        let mut out = vec![(key << 3) as u8];
        while value > 127 {
            out.push((value & 127) as u8 | 128);
            value >>= 7;
        }
        out.push(value as u8);
        out
    }

    /// Keys from 16 up need a two-byte tag.
    fn bytes(key: u64, value: &[u8]) -> Vec<u8> {
        let tag = key << 3 | 2;
        let mut out = if tag > 127 {
            vec![(tag & 127) as u8 | 128, (tag >> 7) as u8]
        } else {
            vec![tag as u8]
        };
        assert!(value.len() < 128);
        out.push(value.len() as u8);
        out.extend(value);
        out
    }

    #[test]
    fn reads_a_generation() {
        let usage = [
            number(2, 300),
            number(3, 20),
            number(5, 5000),
            number(9, 30),
            bytes(11, b"req-1"),
        ]
        .concat();
        let time = bytes(
            4,
            &[number(1, 1_790_000_000), number(2, 5_000_000)].concat(),
        );
        let generation = [
            number(3, 77),
            bytes(4, &usage),
            bytes(9, &time),
            bytes(19, b"Claude Opus 5.5 (High)"),
        ]
        .concat();
        let row = read_row(0, &bytes(1, &generation), false).unwrap();
        assert_eq!(row.model, "claude-opus-5-5-high");
        assert_eq!(rate_model(&row.model), "claude-opus-5-5");
        assert_eq!(row.time_ms, Some(1_790_000_000_005));
        let counts = &row.usages[0];
        assert_eq!(counts.keys, ["11:req-1"]);
        let r = &counts.request;
        // Output is the larger of the reported total and thinking plus text.
        assert_eq!((r.input, r.cache_read, r.output), (300, 5000, 30));
    }

    #[test]
    fn model_names_follow_one_spelling() {
        assert_eq!(model_name("Claude 4.5 Sonnet"), "claude-sonnet-4-5");
        assert_eq!(model_name("Gemini 3.8 Flash (Low)"), "gemini-3.8-flash-low");
        assert_eq!(rate_model("gemini-4-neon-medium"), "gemini-4-neon");
        assert_eq!(
            rate_model("gemini-4-hydrogen-tiered-high"),
            "gemini-4-hydrogen"
        );
        assert_eq!(rate_model("gemini-3-flash"), "gemini-3-flash-preview");
        assert!(!is_concrete("gemini-pro-orchestrator"));
    }

    #[test]
    fn a_request_seen_in_two_conversations_counts_once() {
        let candidate = |keys: &[&str], model: &str, output, time_ms| Candidate {
            request: Request {
                time_ms,
                model: model.to_string(),
                output,
                ..Default::default()
            },
            model_id: 5,
            model_quality: if model.is_empty() { 0 } else { 4 },
            time_quality: 2,
            keys: keys.iter().map(|k| k.to_string()).collect(),
        };
        let first = DatabaseUsage {
            candidates: vec![
                candidate(&["11:x"], "", 5, 20),
                candidate(&["7:y"], "", 1, 30),
            ],
            models: vec![],
        };
        // Links the two rows of the first conversation.
        let second = DatabaseUsage {
            candidates: vec![candidate(&["11:x", "7:y"], "gemini-4-neon", 9, 10)],
            models: vec![(5, Some("gemini-4-neon".into()))],
        };
        let sessions = merge(&[("a.db".into(), first), ("b.db".into(), second)]);
        let expected = Request {
            time_ms: 10,
            model: "gemini-4-neon".into(),
            output: 9,
            ..Default::default()
        };
        assert_eq!(sessions["a"].requests, [expected]);
        assert!(sessions["b"].requests.is_empty());
    }

    #[test]
    fn keeps_the_usage_of_deleted_databases() {
        let app = std::env::temp_dir().join(format!("palinex_agy_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&app);
        std::fs::create_dir_all(app.join("conversations")).unwrap();
        let path = app.join("conversations").join("c.db");
        let usage = [number(2, 9), bytes(11, b"r")].concat();
        let generation = bytes(1, &bytes(4, &usage));
        let db = Connection::open(&path).unwrap();
        db.execute_batch("CREATE TABLE gen_metadata (idx INTEGER PRIMARY KEY, data BLOB)")
            .unwrap();
        db.execute("INSERT INTO gen_metadata VALUES (0, ?1)", [generation])
            .unwrap();
        drop(db);

        let conn = crate::adapters::test_support::memory_db();
        let mut errors = Vec::new();
        let apps = [app.clone()];
        let first = read_all(&conn, &apps, &mut errors).unwrap();
        std::fs::remove_file(&path).unwrap();
        let second = read_all(&conn, &apps, &mut errors).unwrap();
        // A damaged file is reported once, not on every scan.
        std::fs::write(app.join("conversations").join("bad.db"), "not a database").unwrap();
        for _ in 0..2 {
            read_all(&conn, &apps, &mut errors).unwrap();
        }
        let _ = std::fs::remove_dir_all(&app);
        assert_eq!(first["c"].requests[0].input, 9);
        assert_eq!(first["c"].digest(), second["c"].digest());
        assert_eq!(errors.len(), 1, "{errors:?}");
    }

    #[test]
    fn requests_land_on_their_replies() {
        let event = |role: &str, time: &str| {
            let mut e = ParsedEvent::new(1, role, "message", "text");
            e.timestamp = Some(time.to_string());
            e.output_tokens = 99;
            e
        };
        let start = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .timestamp_millis();
        let request = |offset, output| Request {
            time_ms: start + offset,
            model: "gemini-4-neon-high".into(),
            output,
            ..Default::default()
        };
        let events = attach(
            vec![
                event("user", "2026-01-01T00:00:00Z"),
                event("assistant", "2026-01-01T00:00:05Z"),
            ],
            &[request(2_000, 1), request(4_000, 2), request(60_000, 3)],
        );
        let seen: Vec<_> = events
            .iter()
            .map(|e| (e.seq, e.event_type.as_str(), e.output_tokens))
            .collect();
        assert_eq!(
            seen,
            [
                (1, "message", 0),
                (2, "usage", 1),
                (3, "message", 2),
                (4, "usage", 3)
            ]
        );
        assert_eq!(events[2].rate_model.as_deref(), Some("gemini-4-neon"));
    }
}
