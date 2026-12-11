//! `ccusage dashboard`: a local web page over the Claude Code usage entries.
//!
//! The server binds to 127.0.0.1 only. Session titles and project paths are
//! private, so a request with a foreign `Host` header gets no data.

use std::{
    collections::{BTreeMap, HashMap},
    fs::File,
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    time::Duration,
};

use ccusage_cli::{SharedArgs, environment::Environment, home::home_dir};
use ccusage_core::{LoadedEntry, Result};
use serde::Serialize;

const PAGE: &str = include_str!("dashboard.html");
const DEFAULT_PORT: u16 = 8787;
const ADVISOR_MARK: &str = ":advisor:";
/// A weekly reset of the subscription limit: Tuesday 2026-12-08 20:00 in Brasília (UTC-3).
const WEEK_RESET_MS: i64 = 1_796_770_800_000;
const WEEK_MS: i64 = 7 * 24 * 60 * 60 * 1000;
const SNAPSHOT_SLOT: &str = r#"<script id="snapshot" type="application/json">null</script>"#;

#[derive(Serialize)]
struct Data {
    sessions: Vec<Session>,
    rows: Vec<Row>,
}

#[derive(Serialize)]
struct Session {
    id: String,
    title: Option<String>,
    project: String,
    /// Set for logs mirrored from another computer.
    machine: Option<String>,
}

/// One (session, day, model, advisor) cell. The page does all further grouping.
#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
struct Row {
    session: usize,
    date: String,
    model: String,
    advisor: bool,
    /// Limit weeks since `WEEK_RESET_MS`; the cut falls inside a calendar day.
    week: i64,
    cost: f64,
    replies: u64,
    /// Prompt tokens: uncached input, cache writes and cache reads.
    context: u64,
    output: u64,
    unpriced: u64,
    last: i64,
}

struct Options {
    port: u16,
    open: bool,
    export: Option<PathBuf>,
}

fn parse_options(args: &[String]) -> std::result::Result<Options, String> {
    let mut options = Options {
        port: DEFAULT_PORT,
        open: true,
        export: None,
    };
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--no-open" => options.open = false,
            "--export" => {
                options.export = Some(args.next().ok_or("--export needs a file path")?.into());
            }
            "--port" => {
                options.port = args
                    .next()
                    .and_then(|value| value.parse().ok())
                    .ok_or("--port needs a number from 0 to 65535")?;
            }
            "-h" | "--help" => {
                return Err("Usage: ccusage dashboard [--port 8787] [--no-open] [--export page.html]".to_string());
            }
            other => return Err(format!("Unknown option for dashboard: {other}")),
        }
    }
    Ok(options)
}

pub(crate) fn run(args: &[String]) -> Result<()> {
    let options = match parse_options(args) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("{message}");
            return Ok(());
        }
    };
    if let Some(file) = options.export {
        std::fs::write(&file, snapshot_page(&load_json()?))?;
        eprintln!("Cópia do painel salva em {}", file.display());
        return Ok(());
    }
    let listener = TcpListener::bind(("127.0.0.1", options.port))?;
    let port = listener.local_addr()?.port();
    let url = format!("http://127.0.0.1:{port}");
    eprintln!("Lendo os logs do Claude Code...");
    let mut data = load_json()?;
    eprintln!("Painel em {url}  (Ctrl+C para parar)");
    if options.open {
        open_browser(&url);
    }
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        // A broken connection from the browser must not stop the server.
        let _ = serve(stream, port, &mut data);
    }
    Ok(())
}

/// A single page with the data inside it, for hosting without this server.
fn snapshot_page(data: &str) -> String {
    // A title with `</script>` must not end the data block.
    let safe = data.replace('<', "\\u003c");
    PAGE.replace(
        SNAPSHOT_SLOT,
        &SNAPSHOT_SLOT.replace(">null<", &format!(">{safe}<")),
    )
}

fn serve(mut stream: TcpStream, port: u16, data: &mut String) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request = String::new();
    reader.read_line(&mut request)?;
    let mut host = String::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("host")
        {
            host = value.trim().to_string();
        }
    }
    if host != format!("127.0.0.1:{port}") && host != format!("localhost:{port}") {
        return respond(&mut stream, "403 Forbidden", "text/plain", "forbidden");
    }
    let target = request.split_whitespace().nth(1).unwrap_or("/");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    match path {
        "/" => respond(&mut stream, "200 OK", "text/html", PAGE),
        "/api/data" => {
            if query == "reload=1" {
                match load_json() {
                    Ok(fresh) => *data = fresh,
                    Err(error) => {
                        return respond(
                            &mut stream,
                            "500 Internal Server Error",
                            "text/plain",
                            &error.to_string(),
                        );
                    }
                }
            }
            respond(&mut stream, "200 OK", "application/json", data)
        }
        _ => respond(&mut stream, "404 Not Found", "text/plain", "not found"),
    }
}

fn respond(stream: &mut TcpStream, status: &str, kind: &str, body: &str) -> std::io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {kind}; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body.as_bytes())
}

fn open_browser(url: &str) {
    let (program, args): (&str, &[&str]) = if cfg!(windows) {
        ("cmd", &["/C", "start", ""])
    } else if cfg!(target_os = "macos") {
        ("open", &[])
    } else {
        ("xdg-open", &[])
    };
    if std::process::Command::new(program)
        .args(args)
        .arg(url)
        .spawn()
        .is_err()
    {
        eprintln!("Abra {url} no navegador.");
    }
}

fn load_json() -> Result<String> {
    let mut shared = SharedArgs::with_defaults();
    // Keeps the loader's progress spinner out of the terminal.
    shared.json = true;
    let entries = ccusage_adapter_claude::load_entries(&shared, None)?;
    let (mut data, paths) = aggregate(&entries);
    let roots = projects_roots();
    for (session, project_path) in data.sessions.iter_mut().zip(paths) {
        session.machine = roots
            .iter()
            .find(|root| root.join(&project_path).is_dir())
            .and_then(|root| machine_name(root));
        let file = roots
            .iter()
            .map(|root| root.join(&project_path).join(format!("{}.jsonl", session.id)))
            .find(|file| file.is_file());
        let Some(file) = file else { continue };
        let info = read_session_info(file);
        session.title = info.title;
        if let Some(cwd) = info.cwd {
            session.project = folder_name(&cwd);
        }
    }
    Ok(serde_json::to_string(&data).unwrap_or_else(|_| "{}".to_string()))
}

/// Groups entries into rows. Also returns each session's log folder.
fn aggregate(entries: &[LoadedEntry]) -> (Data, Vec<String>) {
    let mut sessions = Vec::new();
    let mut paths = Vec::new();
    let mut index = HashMap::new();
    let mut rows: BTreeMap<(usize, String, String, bool, i64), Row> = BTreeMap::new();
    for entry in entries {
        let session = *index.entry(entry.session_id.clone()).or_insert_with(|| {
            sessions.push(Session {
                id: entry.session_id.to_string(),
                title: None,
                project: entry.project_path.to_string(),
                machine: None,
            });
            paths.push(entry.project_path.to_string());
            sessions.len() - 1
        });
        let advisor = entry
            .message_id
            .as_deref()
            .is_some_and(|id| id.contains(ADVISOR_MARK));
        let date = limit_day(entry.timestamp.as_millis()).unwrap_or_else(|| entry.date.to_string());
        let model = entry.model.clone().unwrap_or_else(|| "desconhecido".to_string());
        let week = limit_week(entry.timestamp.as_millis());
        let row = rows
            .entry((session, date.clone(), model.clone(), advisor, week))
            .or_insert_with(|| Row {
                session,
                date,
                model,
                advisor,
                week,
                ..Row::default()
            });
        let usage = &entry.usage;
        row.cost += entry.cost;
        row.replies += 1;
        row.context += usage.input_tokens
            + usage.cache_creation_token_count()
            + usage.cache_read_input_tokens;
        row.output += usage.output_tokens;
        row.unpriced += u64::from(entry.missing_pricing_model.is_some());
        row.last = row.last.max(entry.timestamp.as_millis());
    }
    let data = Data {
        sessions,
        rows: rows.into_values().collect(),
    };
    (data, paths)
}

fn limit_week(timestamp_ms: i64) -> i64 {
    (timestamp_ms - WEEK_RESET_MS).div_euclid(WEEK_MS)
}

/// A day runs from 20:00 to 20:00 in Brasília and takes the date it ends on.
/// 20:00 at UTC-3 is 23:00 UTC, so one hour ahead of UTC gives that date.
fn limit_day(timestamp_ms: i64) -> Option<String> {
    let shifted = jiff::Timestamp::from_millisecond(timestamp_ms + 60 * 60 * 1000).ok()?;
    // A timestamp prints in UTC as RFC 3339, so the first ten bytes are the date.
    shifted.to_string().get(..10).map(str::to_string)
}

fn projects_roots() -> Vec<PathBuf> {
    let configured = Environment::current()
        .var_os("CLAUDE_CONFIG_DIR")
        .map(|value| value.to_string_lossy().into_owned());
    let bases: Vec<PathBuf> = match configured {
        Some(value) => value.split(',').map(|part| PathBuf::from(part.trim())).collect(),
        None => home_dir()
            .map(|home| vec![home.join(".config").join("claude"), home.join(".claude")])
            .unwrap_or_default(),
    };
    bases.into_iter().map(|base| base.join("projects")).collect()
}

/// A mirrored log folder says where it came from in `maquina.txt`, beside `projects`.
fn machine_name(root: &std::path::Path) -> Option<String> {
    let name = std::fs::read_to_string(root.parent()?.join("maquina.txt")).ok()?;
    Some(name.trim().to_string()).filter(|name| !name.is_empty())
}

#[derive(Default)]
struct SessionInfo {
    title: Option<String>,
    cwd: Option<String>,
}

fn read_session_info(file: PathBuf) -> SessionInfo {
    let Ok(file) = File::open(file) else {
        return SessionInfo::default();
    };
    session_info(BufReader::with_capacity(1 << 16, file))
}

/// A title the user typed wins over a generated one. The latest of each counts.
fn session_info(mut reader: impl BufRead) -> SessionInfo {
    let title_mark = memchr::memmem::Finder::new(b"-title\"");
    let cwd_mark = memchr::memmem::Finder::new(b"\"cwd\":");
    let mut custom = None;
    let mut generated = None;
    let mut cwd = None;
    let mut line = Vec::new();
    loop {
        line.clear();
        if !matches!(reader.read_until(b'\n', &mut line), Ok(read) if read > 0) {
            break;
        }
        let wants_cwd = cwd.is_none() && cwd_mark.find(&line).is_some();
        if !wants_cwd && title_mark.find(&line).is_none() {
            continue;
        }
        let Ok(record) = serde_json::from_slice::<serde_json::Value>(&line) else {
            continue;
        };
        let text = |key: &str| {
            record
                .get(key)
                .and_then(serde_json::Value::as_str)
                .filter(|value| !value.trim().is_empty())
                .map(str::to_string)
        };
        match record.get("type").and_then(serde_json::Value::as_str) {
            Some("custom-title") => custom = text("customTitle").or(custom),
            Some("ai-title") => generated = text("aiTitle").or(generated),
            _ => {}
        }
        if cwd.is_none() {
            cwd = text("cwd");
        }
    }
    SessionInfo {
        title: custom.or(generated),
        cwd,
    }
}

fn folder_name(path: &str) -> String {
    path.rsplit(['/', '\\'])
        .find(|part| !part.is_empty())
        .unwrap_or(path)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_the_typed_title_over_a_later_generated_one() {
        let log = concat!(
            r#"{"type":"user","cwd":"C:\\work\\demo"}"#,
            "\n",
            r#"{"type":"ai-title","aiTitle":"first guess"}"#,
            "\n",
            r#"{"type":"custom-title","customTitle":"my name"}"#,
            "\n",
            r#"{"type":"ai-title","aiTitle":"later guess"}"#,
            "\n",
        );
        let info = session_info(log.as_bytes());

        assert_eq!(info.title.as_deref(), Some("my name"));
        assert_eq!(info.cwd.as_deref().map(folder_name).as_deref(), Some("demo"));
    }

    #[test]
    fn keeps_a_title_from_closing_the_data_block() {
        assert!(PAGE.contains(SNAPSHOT_SLOT));
        let page = snapshot_page(r#"{"title":"</script><b>"}"#);

        assert!(page.contains(r#"{"title":"\u003c/script>\u003cb>"}"#));
    }

    #[test]
    fn starts_a_new_limit_week_on_tuesday_at_20h() {
        // 2026-12-15T23:00:00Z is the following Tuesday, 20:00 in Brasília.
        let next = 1_797_375_600_000;

        assert_eq!(limit_week(next - 1), 0);
        assert_eq!(limit_week(next), 1);
        assert_eq!(limit_week(WEEK_RESET_MS - 1), -1);
    }

    #[test]
    fn turns_the_day_at_20h() {
        assert_eq!(limit_day(WEEK_RESET_MS - 1).as_deref(), Some("2026-12-08"));
        assert_eq!(limit_day(WEEK_RESET_MS).as_deref(), Some("2026-12-09"));
    }

    #[test]
    fn rejects_unknown_options() {
        assert!(parse_options(&["--nope".to_string()]).is_err());
        assert_eq!(
            parse_options(&["--port".to_string(), "9000".to_string()])
                .map(|options| options.port),
            Ok(9000)
        );
    }
}
