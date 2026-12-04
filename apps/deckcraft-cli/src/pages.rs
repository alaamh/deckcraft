//! `deckcraft-cli pages`: a presentation from drawn pages (crate `deckcraft-svgdeck`).

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use deckcraft_svgdeck::{MAX_NOTES_BYTES, MAX_PAGE_BYTES, MAX_PAGES, Page};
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
        return Err(Failure::Failed("pages needs (DIR | -) and OUT.pptx".into()));
    };
    if !out.to_ascii_lowercase().ends_with(".pptx") {
        return Err(Failure::Failed(format!("{out}: pages writes .pptx only")));
    }
    let owned = if input == "-" { from_stdin()? } else { from_dir(Path::new(input))? };
    let pages: Vec<Page<'_>> = owned.iter().map(|(svg, notes)| Page { svg, notes: notes.as_deref() }).collect();
    let deck = deckcraft_svgdeck::compile(&pages).map_err(|e| match e {
        deckcraft_svgdeck::Error::Page { .. } | deckcraft_svgdeck::Error::NoPages | deckcraft_svgdeck::Error::TooManyPages => {
            Failure::Page(e.to_string())
        }
        deckcraft_svgdeck::Error::NoIds => Failure::Failed(e.to_string()),
    })?;
    let bytes = deckcraft_pptx::export(&deck).map_err(|e| Failure::Failed(e.to_string()))?;
    std::fs::write(out, bytes).map_err(|e| Failure::Failed(format!("{out}: {e}")))?;
    Ok(out.clone())
}

fn read_bounded(path: &Path, max: usize) -> Result<String, Failure> {
    let len = std::fs::metadata(path).map_err(|e| Failure::Failed(format!("{}: {e}", path.display())))?.len();
    if len > max as u64 {
        return Err(Failure::Page(format!("{}: larger than {max} bytes", path.display())));
    }
    std::fs::read_to_string(path).map_err(|e| Failure::Failed(format!("{}: {e}", path.display())))
}

fn from_dir(dir: &Path) -> Result<Vec<(String, Option<String>)>, Failure> {
    let entries = std::fs::read_dir(dir).map_err(|e| Failure::Failed(format!("{}: {e}", dir.display())))?;
    let mut svgs: Vec<PathBuf> =
        entries.filter_map(Result::ok).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("svg"))).collect();
    if svgs.len() > MAX_PAGES {
        return Err(Failure::Page(deckcraft_svgdeck::Error::TooManyPages.to_string()));
    }
    svgs.sort();
    svgs.iter()
        .map(|svg| {
            let notes = ["md", "txt"].iter().map(|x| svg.with_extension(x)).find(|p| p.is_file());
            let notes = notes.map(|n| read_bounded(&n, MAX_NOTES_BYTES)).transpose()?;
            Ok((read_bounded(svg, MAX_PAGE_BYTES)?, notes))
        })
        .collect()
}

fn from_stdin() -> Result<Vec<(String, Option<String>)>, Failure> {
    let mut text = String::new();
    std::io::stdin().take(MAX_INPUT_BYTES).read_to_string(&mut text).map_err(|e| Failure::Failed(format!("standard input: {e}")))?;
    let v: Value = serde_json::from_str(&text).map_err(|e| Failure::Failed(format!("standard input is not JSON: {e}")))?;
    let list = v.get("pages").and_then(Value::as_array).ok_or_else(|| Failure::Failed("standard input has no \"pages\" list".into()))?;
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
