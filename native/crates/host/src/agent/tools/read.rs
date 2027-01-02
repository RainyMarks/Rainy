//! `read`: a line-numbered window of a text file.

use std::fmt::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::encoding::{Encoding, decode};
use super::{Tool, ToolContext, ToolOutput, Updates, params, spec, version_of};
use crate::agent::budget::TextCost;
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
pub fn window<T: AsRef<str>>(lines: impl Iterator<Item = T>, offset: usize, limit: usize, display: &str) -> Result<Window, String> {
    window_cancellable(lines, offset, limit, display, None, false)
}

fn window_cancellable<T: AsRef<str>>(lines: impl Iterator<Item = T>, offset: usize, limit: usize, display: &str, cancelled: Option<&AtomicBool>, stop_after_window: bool) -> Result<Window, String> {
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
        let raw = raw.as_ref();
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let prefix = if line.len() > MAX_LINE_LENGTH { crate::text::truncate_chars(line, MAX_LINE_LENGTH) } else { line };
        let text = if prefix.len() < line.len() { format!("{prefix}... (line truncated to {MAX_LINE_LENGTH} chars)") } else { line.to_owned() };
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

fn footer(out: &mut impl Write, offset: usize, end: usize, window: &Window) {
    if end >= offset {
        let _ = out.write_char('\n');
    }
    if window.capped {
        let _ = writeln!(out, "(Output capped. Showing lines {offset}-{end}. Use offset={} to continue.)", end + 1);
    } else if end < window.total {
        let _ = writeln!(out, "(Showing lines {offset}-{end} of {}. Use offset={} to continue.)", window.total, end + 1);
    } else {
        let _ = writeln!(out, "(End of file - total {} lines)", window.total);
    }
    let _ = out.write_str("</content>");
}

/// Return complete numbered lines. A single line can exceed the soft budget so every page advances.
fn format(display: &str, offset: usize, window: &Window, encoding: Option<&str>, tokens: Option<u64>) -> (String, usize) {
    let mut output = format!("<path>{display}</path>\n<type>file</type>\n");
    if let Some(encoding) = encoding {
        let _ = writeln!(output, "<encoding>{encoding}</encoding>");
    }
    output.push_str("<content>\n");
    let mut budget = tokens.map(|limit| (limit, TextCost::of(&output)));
    let (mut kept, mut count) = (output.len(), 0);
    for (index, (number, text)) in window.lines.iter().enumerate() {
        let start = output.len();
        let _ = writeln!(output, "{number}: {text}");
        if let Some((limit, body)) = &mut budget {
            body.add_str(&output[start..]);
            if index > 0 && body.tokens() > *limit {
                break;
            }
            let mut cost = *body;
            footer(&mut cost, offset, *number, window);
            if index > 0 && cost.tokens() > *limit {
                // The shorter EOF footer can make the entire file fit even if a continuation would not.
                continue;
            }
        }
        (kept, count) = (output.len(), index + 1);
    }
    output.truncate(kept);
    footer(&mut output, offset, offset.saturating_sub(1) + count, window);
    (output, count)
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

/// Borrow even the lines scanned only for the total. Strip exactly one CR in the shared window code.
fn split_lines(text: &str) -> impl Iterator<Item = &str> {
    text.split_terminator('\n')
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
                    "limit": { "type": "number", "description": format!("Line limit (1-{MAX_LINES}). Omit for a token-budgeted page. Continue with the suggested offset.") },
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
        let tokens = params.limit.is_none().then(|| (self.context.tool_tokens)());
        let (output, count) = format(&display, offset, &window, encoding.as_deref(), tokens);
        Ok(ToolOutput::text(
            output,
            json!({ "path": display, "offset": offset, "lineCount": count, "totalLines": window.total }),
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
    use crate::agent::budget::estimate_text;
    use rainy_protocol::chat::ResultContent;

    #[test]
    fn windows_lines_like_3x() {
        let text = "one\r\ntwo\nthree\n";
        let window = window(split_lines(text), 2, 1, "a.txt").unwrap();
        assert_eq!((window.lines.clone(), window.total), (vec![(2, "two".to_owned())], 3));
        assert_eq!(format("a.txt", 2, &window, None, None).0, "<path>a.txt</path>\n<type>file</type>\n<content>\n2: two\n\n(Showing lines 2-2 of 3. Use offset=3 to continue.)\n</content>");
        assert!(super::window(split_lines("a\n"), 5, 10, "a.txt").is_err());
        assert_eq!(super::window(split_lines(""), 1, 10, "e").unwrap().total, 0);
        let blanks = super::window(split_lines("\n\r\nend\r\r\n"), 1, 10, "e").unwrap();
        assert_eq!(blanks.lines, [(1, String::new()), (2, String::new()), (3, "end\r".into())]);
        assert!(window_cancellable(split_lines(text), 1, 1, "a.txt", Some(&AtomicBool::new(true)), false).is_err());
    }

    #[test]
    fn default_pages_use_the_model_budget_and_resume_without_gaps() {
        const BUDGET: u64 = 163;
        let dir = tempfile::tempdir().unwrap();
        let path = "雨.txt";
        let lines: Vec<_> = (1..=60).map(|n| format!("sample {n} UTF-16 中文内容 😀")).collect();
        let bytes = super::super::encoding::encode(Encoding::Utf16Le, true, &lines.join("\r\n")).unwrap();
        std::fs::write(dir.path().join(path), bytes).unwrap();
        let mut context = super::super::test_context(dir.path());
        context.tool_tokens = Arc::new(|| BUDGET);
        let tool = Read::new(context);
        let read = |args| tool.run(args, &AtomicBool::new(false)).unwrap();
        let mut offset = 1;
        while offset <= lines.len() {
            let page = read(json!({ "file_path": path, "offset": offset }));
            let details = page.details.unwrap();
            let count = details["lineCount"].as_u64().unwrap() as usize;
            assert!(count > 0 && count < lines.len());
            assert_eq!(details["totalLines"], lines.len());
            let ResultContent::Text { text } = &page.content[0] else { panic!("expected read text") };
            assert!(text.contains("<encoding>UTF-16LE</encoding>"));
            assert!(estimate_text(text) <= BUDGET);
            let body = text.split_once("<content>\n").unwrap().1.split_once("\n\n").unwrap().0;
            let expected: Vec<_> = (offset..offset + count).map(|n| format!("{n}: {}", lines[n - 1])).collect();
            assert_eq!(body, expected.join("\n"));
            offset += count;
            if offset <= lines.len() {
                assert!(text.contains(&format!("Use offset={offset} to continue.")));
            } else {
                assert!(text.contains("(End of file - total 60 lines)"));
            }
        }
        let explicit = read(json!({ "file_path": path, "limit": lines.len() }));
        assert_eq!(explicit.details.unwrap()["lineCount"], lines.len());
        assert!(matches!(&explicit.content[0], ResultContent::Text { text } if estimate_text(text) > BUDGET));
    }

    #[test]
    fn a_shorter_eof_footer_can_fit_the_last_lines() {
        let source = "a\nb\nc\n";
        let page = window(split_lines(source), 1, MAX_LINES, "a").unwrap();
        let full = format("a", 1, &page, None, None);
        let budget = estimate_text(&full.0);
        assert_eq!(format("a", 1, &page, None, Some(budget)), full);
    }

    #[test]
    fn budget_keeps_one_whole_line_and_only_truncates_beyond_the_character_limit() {
        let line = "雨".repeat(MAX_LINE_LENGTH);
        let source = format!("{line}\r\n{line}x\r\nlast");
        let first = window(split_lines(&source), 1, MAX_LINES, "a").unwrap();
        let (text, count) = format("a", 1, &first, None, Some(100));
        assert_eq!(count, 1);
        assert!(text.contains(&format!("1: {line}\n\n")) && text.contains("Use offset=2"));
        let streamed = window_cancellable(capped_lines(std::io::Cursor::new(source)), 2, 1, "a", None, true).unwrap();
        let (text, count) = format("a", 2, &streamed, None, Some(100));
        assert_eq!(count, 1);
        assert!(text.contains(&format!("2: {line}... (line truncated to {MAX_LINE_LENGTH} chars)")));
        assert!(text.contains("Output capped. Showing lines 2-2. Use offset=3"));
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
