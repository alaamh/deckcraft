//! `deckcraft-cli pages`: a presentation from drawn pages (crate `deckcraft-svgdeck`).

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use deckcraft_svgdeck::{MAX_DECK_BYTES, MAX_NOTES_BYTES, MAX_PAGE_BYTES, MAX_PAGES, Page};
use serde_json::Value;

/// Bytes the JSON on standard input may have.
const MAX_INPUT_BYTES: u64 = 256 << 20;

/// Why nothing was written.
enum Failure {
    /// Exit 1.
    Failed(String),
    /// Exit 2: a page broke the page contract; the author can fix it.
    Page(String),
}

pub fn main(args: &[String]) -> ExitCode {
    if args.first().is_some_and(|a| a == "--help" || a == "-h") {
        println!("{}", crate::help::page("pages").unwrap_or_default());
        return ExitCode::SUCCESS;
    }
    match run(args) {
        Ok(out) => {
            println!("{out}");
            ExitCode::SUCCESS
        }
        Err(Failure::Failed(e)) => {
            eprintln!("deckcraft-cli: {e}");
            ExitCode::FAILURE
        }
        Err(Failure::Page(e)) => {
            eprintln!("{e}");
            ExitCode::from(2)
        }
    }
}

fn run(args: &[String]) -> Result<String, Failure> {
    let (Some(input), Some(out), None) = (args.first(), args.get(1), args.get(2)) else {
        return Err(Failure::Failed("pages needs (DIR | FILE.json | -) and OUT.pptx".into()));
    };
    if !out.to_ascii_lowercase().ends_with(".pptx") {
        return Err(Failure::Failed(format!("{out}: pages writes .pptx only")));
    }
    let owned = if input == "-" {
        from_stdin()?
    } else if input.to_ascii_lowercase().ends_with(".json") {
        from_json_file(Path::new(input))?
    } else {
        from_dir(Path::new(input))?
    };
    let pages: Vec<Page<'_>> = owned.iter().map(|(svg, notes)| Page { svg, notes: notes.as_deref() }).collect();
    let deck = deckcraft_svgdeck::compile(&pages).map_err(|e| match e {
        deckcraft_svgdeck::Error::Page { .. }
        | deckcraft_svgdeck::Error::NoPages
        | deckcraft_svgdeck::Error::TooManyPages
        | deckcraft_svgdeck::Error::TooLarge
        | deckcraft_svgdeck::Error::TooManyElements { .. } => Failure::Page(e.to_string()),
        deckcraft_svgdeck::Error::NoIds => Failure::Failed(e.to_string()),
    })?;
    let bytes = deckcraft_pptx::export(&deck).map_err(|e| Failure::Failed(e.to_string()))?;
    std::fs::write(out, bytes).map_err(|e| Failure::Failed(format!("{out}: {e}")))?;
    Ok(out.clone())
}

/// The text of a regular file of at most `max` bytes. A link, a folder or a device is refused,
/// and the file is opened once and read through a bound, so it cannot be swapped for another
/// or grow between the check and the read.
fn read_bounded(path: &Path, max: usize) -> Result<String, Failure> {
    let failed = |e: std::io::Error| Failure::Failed(format!("{}: {e}", path.display()));
    let not_a_file = || Failure::Page(format!("{}: not a regular file (a link, a folder or a device)", path.display()));
    let named = std::fs::symlink_metadata(path).map_err(failed)?;
    if !named.file_type().is_file() {
        return Err(not_a_file());
    }
    let file = std::fs::File::open(path).map_err(failed)?;
    let opened = file.metadata().map_err(failed)?;
    if !opened.is_file() || !same_file(&named, &opened) {
        return Err(not_a_file());
    }
    let mut text = String::new();
    file.take(max as u64 + 1).read_to_string(&mut text).map_err(failed)?;
    if text.len() > max {
        return Err(Failure::Page(format!("{}: larger than {max} bytes", path.display())));
    }
    Ok(text)
}

#[cfg(unix)]
fn same_file(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    (a.dev(), a.ino()) == (b.dev(), b.ino())
}

#[cfg(not(unix))]
fn same_file(_: &std::fs::Metadata, _: &std::fs::Metadata) -> bool {
    true
}

fn from_dir(dir: &Path) -> Result<Vec<(String, Option<String>)>, Failure> {
    let entries = std::fs::read_dir(dir).map_err(|e| Failure::Failed(format!("{}: {e}", dir.display())))?;
    let mut svgs: Vec<PathBuf> =
        entries.filter_map(Result::ok).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("svg"))).collect();
    if svgs.len() > MAX_PAGES {
        return Err(Failure::Page(deckcraft_svgdeck::Error::TooManyPages.to_string()));
    }
    svgs.sort();
    let mut total = 0usize;
    let mut out = Vec::with_capacity(svgs.len());
    for svg in &svgs {
        let notes = ["md", "txt"].iter().map(|x| svg.with_extension(x)).find(|p| std::fs::symlink_metadata(p).is_ok());
        let notes = notes.map(|n| read_bounded(&n, MAX_NOTES_BYTES)).transpose()?;
        let page = read_bounded(svg, MAX_PAGE_BYTES)?;
        total = total.saturating_add(page.len()).saturating_add(notes.as_ref().map_or(0, String::len));
        if total > MAX_DECK_BYTES {
            return Err(Failure::Page(deckcraft_svgdeck::Error::TooLarge.to_string()));
        }
        out.push((page, notes));
    }
    Ok(out)
}

fn from_stdin() -> Result<Vec<(String, Option<String>)>, Failure> {
    let mut text = String::new();
    std::io::stdin().take(MAX_INPUT_BYTES).read_to_string(&mut text).map_err(|e| Failure::Failed(format!("standard input: {e}")))?;
    pages_of_json(&text, "standard input")
}

/// The pages' JSON (the form `-` reads) as a regular file, for a caller that has no standard input
/// to give: the same bounds, and a link, a folder or a device is refused.
fn from_json_file(path: &Path) -> Result<Vec<(String, Option<String>)>, Failure> {
    let text = read_bounded(path, MAX_INPUT_BYTES as usize)?;
    pages_of_json(&text, &path.display().to_string())
}

fn pages_of_json(text: &str, from: &str) -> Result<Vec<(String, Option<String>)>, Failure> {
    let v: Value = serde_json::from_str(text).map_err(|e| Failure::Failed(format!("{from} is not JSON: {e}")))?;
    let list = v.get("pages").and_then(Value::as_array).ok_or_else(|| Failure::Failed(format!("{from} has no \"pages\" list")))?;
    if list.len() > MAX_PAGES {
        return Err(Failure::Page(deckcraft_svgdeck::Error::TooManyPages.to_string()));
    }
    list.iter()
        .enumerate()
        .map(|(i, p)| {
            let svg = p.get("svg").and_then(Value::as_str).ok_or_else(|| Failure::Page(format!("page {}: it has no \"svg\" text", i + 1)))?;
            let notes = p.get("notes").and_then(Value::as_str).map(str::to_string);
            Ok((svg.to_string(), notes))
        })
        .collect()
}
