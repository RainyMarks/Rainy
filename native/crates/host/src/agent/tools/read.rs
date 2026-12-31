//! `read`: a line-numbered window of a text file.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::encoding::{Encoding, decode};
use super::{Tool, ToolContext, ToolOutput, Updates, params, spec, version_of};
use crate::agent::llm::ToolSpec;

/// Lines returned by one call.
pub const MAX_LINES: usize = 2000;
/// Characters kept per line.
pub const MAX_LINE_LENGTH: usize = 2000;
/// Bytes of selected output per call.
pub const MAX_BYTES: usize = 50 * 1024;
/// Files up to this size are read whole, so their encoding is recognized; larger ones are streamed as UTF-8.
const DECODE_MAX_BYTES: u64 = 16 * 1024 * 1024;

/// Selected lines of a file.
pub struct Window {
    pub lines: Vec<(usize, String)>,
    pub total: usize,
    pub capped: bool,
}

/// The window `offset..offset+limit` (1-based) of a sequence of lines.
#[allow(dead_code)]
pub fn window(lines: impl Iterator<Item = String>, offset: usize, limit: usize, display: &str) -> Result<Window, String> {
    window_cancellable(lines, offset, limit, display, None, false)
}

fn window_cancellable(lines: impl Iterator<Item = String>, offset: usize, limit: usize, display: &str, cancelled: Option<&AtomicBool>, stop_after_window: bool) -> Result<Window, String> {
    let mut window = Window { lines: Vec::new(), total: 0, capped: false };
    let mut bytes = 0;
    for raw in lines {
        if window.total & 1023 == 0 && cancelled.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return Err("tool call aborted".into());
        }
        window.total += 1;
        if window.capped || window.total < offset || window.lines.len() >= limit {
            if stop_after_window && (window.capped || window.lines.len() >= limit) {
                window.capped = true;
                break;
            }
            continue;
        }
        let line = raw.strip_suffix('\r').unwrap_or(&raw);
        let text = if line.chars().count() > MAX_LINE_LENGTH { format!("{}... (line truncated to {MAX_LINE_LENGTH} chars)", crate::text::truncate_chars(line, MAX_LINE_LENGTH)) } else { line.to_owned() };
        let size = text.len() + usize::from(!window.lines.is_empty());
        if bytes + size > MAX_BYTES {
            window.capped = true;
            if stop_after_window {
                break;
            }
            continue;
        }
        bytes += size;
        window.lines.push((window.total, text));
    }
    if !window.capped && offset > window.total && !(window.total == 0 && offset == 1) {
        return Err(format!("offset {offset} is out of range for \"{display}\" ({} lines)", window.total));
    }
    Ok(window)
}

/// `<path>…</path><type>file</type><content>…</content>`.
pub fn format(display: &str, offset: usize, window: &Window, encoding: Option<&str>) -> String {
    let end = window.lines.last().map_or(offset.saturating_sub(1), |(number, _)| *number);
    let footer = if window.capped {
        format!("(Output capped. Showing lines {offset}-{end}. Use offset={} to continue.)", end + 1)
    } else if end < window.total {
        format!("(Showing lines {offset}-{end} of {}. Use offset={} to continue.)", window.total, end + 1)
    } else {
        format!("(End of file - total {} lines)", window.total)
    };
    let body = if window.lines.is_empty() { footer } else { format!("{}\n\n{footer}", window.lines.iter().map(|(number, text)| format!("{number}: {text}")).collect::<Vec<_>>().join("\n")) };
    let encoding = encoding.map_or_else(String::new, |encoding| format!("<encoding>{encoding}</encoding>\n"));
    format!("<path>{display}</path>\n<type>file</type>\n{encoding}<content>\n{body}\n</content>")
}

/// Bytes kept of one line of a file too large to decode whole: enough for more than [`MAX_LINE_LENGTH`] characters, so
/// the line still shows as truncated, without holding a file with no line breaks in memory.
const KEPT_LINE_BYTES: usize = (MAX_LINE_LENGTH + 1) * 4;

/// The lines of a large file, each cut to [`KEPT_LINE_BYTES`]; reading stops at the first error.
fn capped_lines(mut reader: impl std::io::BufRead) -> impl Iterator<Item = String> {
    let mut done = false;
    std::iter::from_fn(move || {
        if done {
            return None;
        }
        let mut line = Vec::new();
        let mut any = false;
        loop {
            let buffer = match reader.fill_buf() {
                Ok(buffer) => buffer,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    done = true;
                    break;
                }
            };
            if buffer.is_empty() {
                done = true;
                break;
            }
            any = true;
            let (part, used, end) = match buffer.iter().position(|&byte| byte == b'\n') {
                Some(at) => (&buffer[..at], at + 1, true),
                None => (buffer, buffer.len(), false),
            };
            let room = KEPT_LINE_BYTES.saturating_sub(line.len());
            line.extend_from_slice(&part[..part.len().min(room)]);
            reader.consume(used);
            if end {
                break;
            }
        }
        any.then(|| String::from_utf8_lossy(&line).into_owned())
    })
}

/// Lines of text the way a file splits them: a final newline ends the last line rather than starting another.
fn split_lines(text: &str) -> impl Iterator<Item = String> + '_ {
    let trimmed = text.strip_suffix('\n').unwrap_or(text);
    let empty = text.is_empty();
    trimmed.split('\n').map(str::to_owned).filter(move |_| !empty)
}

#[derive(Deserialize)]
struct Params {
    file_path: String,
    offset: Option<f64>,
    limit: Option<f64>,
}

fn positive(value: Option<f64>, name: &str, fallback: usize) -> Result<usize, String> {
    match value {
        None => Ok(fallback),
        Some(number) if number.fract() == 0.0 && number >= 1.0 => Ok(number as usize),
        Some(_) => Err(format!("invalid {name}: expected a positive integer")),
    }
}

pub struct Read {
    context: ToolContext,
    spec: ToolSpec,
}

impl Read {
    pub fn new(context: ToolContext) -> Self {
        let spec = spec(
            "read",
            "Read a file or a bounded line range. Use small ranges for large files.",
            json!({
                "type": "object",
                "properties": {
                    "file_path": { "type": "string", "description": "Path to read, resolved by the filesystem backend." },
                    "offset": { "type": "number", "description": "1-based first line to return. Defaults to 1." },
                    "limit": { "type": "number", "description": format!("Maximum number of lines to return. Defaults to {MAX_LINES}.") },
                },
                "required": ["file_path"],
            }),
        );
        Self { context, spec }
    }

    fn run(&self, args: Value, cancelled: &AtomicBool) -> Result<ToolOutput, String> {
        let params: Params = params(args)?;
        let offset = positive(params.offset, "offset", 1)?;
        let limit = positive(params.limit, "limit", MAX_LINES)?;
        if limit > MAX_LINES {
            return Err(format!("invalid limit: must be at most {MAX_LINES}"));
        }
        if cancelled.load(Ordering::Relaxed) {
            return Err("tool call aborted".into());
        }
        let (absolute, display) = self.context.resolve(&params.file_path)?;
        let Some(version) = version_of(&absolute)? else {
            self.context.observations.record(&absolute, None);
            return Err(format!("cannot read \"{display}\": not found"));
        };
        let info = std::fs::metadata(&absolute).map_err(|error| error.to_string())?;
        if !info.is_file() {
            return Err(format!("cannot read \"{display}\": not a regular file"));
        }
        let (window, encoding) = if info.len() <= DECODE_MAX_BYTES {
            let bytes = std::fs::read(&absolute).map_err(|error| error.to_string())?;
            let decoded = decode(&bytes).ok_or_else(|| format!("cannot read \"{display}\": it is a binary file ({} bytes) or its text encoding is not supported", info.len()))?;
            let encoding = if decoded.encoding != Encoding::Utf8 {
                Some(decoded.encoding.label().to_owned())
            } else if decoded.damaged {
                Some("UTF-8 with invalid bytes, shown as U+FFFD; edit will refuse this file".to_owned())
            } else {
                None
            };
            (window_cancellable(split_lines(&decoded.text), offset, limit, &display, Some(cancelled), false)?, encoding)
        } else {
            // For files larger than `DECODE_MAX_BYTES`, stop streaming once the requested window is full so reading
            // lines 1..50 of a multi-gigabyte log does not scan the entire file to EOF.
            let file = std::fs::File::open(&absolute).map_err(|error| error.to_string())?;
            (window_cancellable(capped_lines(std::io::BufReader::new(file)), offset, limit, &display, Some(cancelled), true)?, None)
        };
        self.context.observations.record(&absolute, Some(version));
        self.context.touched(&absolute);
        Ok(ToolOutput::text(
            format(&display, offset, &window, encoding.as_deref()),
            json!({ "path": display, "offset": offset, "lineCount": window.lines.len(), "totalLines": window.total }),
        ))
    }
}

impl Tool for Read {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn sequential(&self) -> bool {
        false
    }

    fn execute(&self, _call_id: String, args: Value, cancel: CancellationToken, _updates: Updates) -> BoxFuture<'_, Result<ToolOutput, String>> {
        Box::pin(async move {
            let tool = Read { context: self.context.clone(), spec: self.spec.clone() };
            let cancelled = Arc::new(AtomicBool::new(false));
            let flag = cancelled.clone();
            let task = tokio::task::spawn_blocking(move || tool.run(args, &flag));
            tokio::select! {
                result = task => result.map_err(|error| error.to_string())?,
                () = cancel.cancelled() => {
                    cancelled.store(true, Ordering::Relaxed);
                    Err("tool call aborted".into())
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_lines_like_3x() {
        let text = "one\r\ntwo\nthree\n";
        let window = window(split_lines(text), 2, 1, "a.txt").unwrap();
        assert_eq!((window.lines.clone(), window.total), (vec![(2, "two".to_owned())], 3));
        assert_eq!(format("a.txt", 2, &window, None), "<path>a.txt</path>\n<type>file</type>\n<content>\n2: two\n\n(Showing lines 2-2 of 3. Use offset=3 to continue.)\n</content>");
        assert!(super::window(split_lines("a\n"), 5, 10, "a.txt").is_err());
        assert_eq!(super::window(split_lines(""), 1, 10, "e").unwrap().total, 0);
    }

    #[test]
    fn a_large_files_lines_are_cut_while_they_are_read() {
        let mut text = vec![b'x'; 3 * 1024 * 1024];
        text.extend_from_slice(b"\nshort\nlast");
        let lines: Vec<String> = capped_lines(std::io::Cursor::new(text)).collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].len(), KEPT_LINE_BYTES);
        assert_eq!((lines[1].as_str(), lines[2].as_str()), ("short", "last"));
        let window = window(lines.into_iter(), 1, 10, "big").unwrap();
        assert!(window.lines[0].1.ends_with(&format!("(line truncated to {MAX_LINE_LENGTH} chars)")));
        // A final line break ends the last line, as for a file read whole.
        assert_eq!(capped_lines(std::io::Cursor::new(b"a\nb\n".to_vec())).collect::<Vec<_>>(), ["a", "b"]);
    }

    #[tokio::test]
    async fn read_is_parallel_and_omits_unused_details_lines_array() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("sample.txt"), "one\ntwo\nthree\n").unwrap();
        let tool = Read::new(super::super::test_context(dir.path()));
        assert!(!tool.sequential());
        let out = tool
            .execute("c1".into(), json!({ "file_path": "sample.txt", "offset": 2, "limit": 2 }), CancellationToken::new(), super::super::no_updates())
            .await
            .unwrap();
        let details = out.details.unwrap();
        assert_eq!(details["path"], "sample.txt");
        assert_eq!(details["offset"], 2);
        assert_eq!(details["lineCount"], 2);
        assert_eq!(details["totalLines"], 3);
        assert!(details.get("lines").is_none());
    }
}
