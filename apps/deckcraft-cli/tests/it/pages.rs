//! `deckcraft-cli pages`: hostile drawn pages finish within a time and a memory budget, and a
//! page or note that is a link to another file is refused (review RV1206A-R-15, RV1206A-R-39,
//! RV1206A2-22).
//!
//! The peak is read with the system's `time` (`-l` on macOS, `-v` with GNU time); where neither
//! is there, the budget test has nothing to measure with and returns.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

/// Most resident memory one page may take, in bytes.
const CEILING: u64 = 256 << 20;
/// Longest one page may take in a test build.
const WALL: Duration = Duration::from_secs(10);

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("deckcraft-cli-pages-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn svg(body: &str) -> String {
    format!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1280 720">{body}</svg>"#)
}

/// `deckcraft-cli pages DIR OUT` under the system's `time`: its output, its peak resident
/// memory in bytes and how long it took.
fn timed_pages(dir: &Path, out: &Path) -> Option<(Output, u64, Duration)> {
    let (flag, unit) = if cfg!(target_os = "macos") { ("-l", 1) } else { ("-v", 1024) };
    let started = Instant::now();
    let o = Command::new("/usr/bin/time").arg(flag).arg(crate::deckcraft_cli()).arg("pages").arg(dir).arg(out).output().ok()?;
    let took = started.elapsed();
    let err = String::from_utf8_lossy(&o.stderr);
    let line = err.lines().find(|l| l.to_ascii_lowercase().contains("maximum resident set size"))?;
    let n: u64 = line.split(|c: char| !c.is_ascii_digit()).rfind(|s| !s.is_empty())?.parse().ok()?;
    Some((o, n * unit, took))
}

/// Texts painted with `url(#g)`, the gradient defined after them, so that a lookup that walks
/// the page walks all of it.
fn url_texts(n: usize) -> String {
    let mut body = String::new();
    for i in 0..n {
        body.push_str(&format!(r#"<text x="{}" y="{}" fill="url(#g)">t{i}</text>"#, i % 1200, 10 + (i / 1200) * 40));
    }
    body.push_str(r##"<defs><linearGradient id="g"><stop offset="0" stop-color="#FF0000"/></linearGradient></defs>"##);
    svg(&body)
}

/// One group of `n` texts painted with `url(#g)`, drawn `uses` times by `<use>`: small as
/// written, large once the parser has copied it.
fn used_texts(n: usize, uses: usize) -> String {
    let mut body = String::from(r##"<defs><linearGradient id="g"><stop offset="0" stop-color="#FF0000"/></linearGradient><g id="u">"##);
    for i in 0..n {
        body.push_str(&format!(r#"<text x="{}" y="{}" fill="url(#g)">t{i}</text>"#, i % 1200, 10 + (i / 1200) * 40));
    }
    body.push_str("</g></defs>");
    for i in 0..uses {
        body.push_str(&format!(r##"<use href="#u" x="{i}"/>"##));
    }
    svg(&body)
}

/// [`used_texts`] with the group's id ending in `end` (a character reference), which the
/// parser keeps as part of the id (RV1331-1).
fn used_texts_ending(end: &str) -> String {
    used_texts(4_990, 190).replace(r#"id="u""#, &format!(r#"id="u{end}""#)).replace(r##"href="#u""##, &format!(r##"href="#u{end}""##))
}

/// One path of 3,000 vertices whose `marker-mid` names a marker of 6,000 rects (RV1331-2).
fn marked_vertices() -> String {
    let rects = r#"<rect width="1" height="1"/>"#.repeat(6_000);
    let d: String = (0..3_000).map(|i| format!(" L{} {}", i % 1200, i % 9)).collect();
    svg(&format!(
        r##"<defs><marker id="m" markerWidth="4" markerHeight="4">{rects}</marker></defs><path d="M0 0{d}" stroke="#000000" marker-mid="url(#m)"/>"##
    ))
}

/// 9,000 markers sharing one id and 9,000 lines naming it (RV1331-5).
fn shared_marker_id() -> String {
    let markers = r#"<marker id="m"/>"#.repeat(9_000);
    let lines: String = (0..9_000).map(|i| format!(r##"<line x1="0" y1="{i}" x2="9" y2="{i}" stroke="#000000" marker-end="url(#m)"/>"##)).collect();
    svg(&format!("<defs>{markers}</defs>{lines}"))
}

/// 9,000 style rules each naming a marker, over 5,000 markers and 5,000 lines (RV1331-5).
fn marker_rules() -> String {
    let rules: String = (0..9_000).map(|i| format!("line{{marker-end:url(#m{})}}", i % 5_000)).collect();
    let markers: String = (0..5_000).map(|i| format!(r#"<marker id="m{i}"/>"#)).collect();
    let lines: String = (0..5_000).map(|i| format!(r##"<line x1="0" y1="{i}" x2="9" y2="{i}" stroke="#000000"/>"##)).collect();
    svg(&format!("<style>{rules}</style><defs>{markers}</defs>{lines}"))
}

/// 200,000 style rules over 19,000 elements, just under the page size bound (RV1331-7: more than
/// 180 s in the SVG parsers' style matching).
fn style_rules() -> String {
    let rules: String = (0..200_000).map(|i| format!(".c{i}{{fill:#F00}}")).collect();
    let mut body = format!("<style>{rules}</style>{}", "<g/>".repeat(19_000));
    let room = deckcraft_svgdeck::MAX_PAGE_BYTES.saturating_sub(svg("").len() + body.len() + 64);
    body.push_str(&" ".repeat(room));
    svg(&body)
}

/// Pages under the page size bound whose few style rules cost far more than their count (review
/// of PR 1335): each ran more than 180 s.
fn costly_style(kind: &str) -> String {
    let deep = |n: usize| format!("{}<rect class=\"x\" width=\"9\" height=\"9\"/>{}", "<g>".repeat(n), "</g>".repeat(n));
    match kind {
        // One compound of 1.9 million classes over 19,000 elements, in four sheets.
        "compound" => {
            let sheet = format!("<style>{}{{fill:#F00}}</style>", ".a".repeat(475_000));
            svg(&format!("{}{}", sheet.repeat(4), "<g class=\"a\"/>".repeat(19_000)))
        }
        // Nine descendant steps over 250 nested groups.
        "descendants" => svg(&format!("<style>y{} .x{{fill:#F00}}</style>{}", " g".repeat(8), deep(250))),
        // A list of 990 selectors sharing 110,000 declarations (45 s and 3.5 GB before PR 1335).
        "list" => {
            let list: Vec<String> = (0..990).map(|i| format!(".c{i}")).collect();
            svg(&format!("<style>{}{{{}}}</style><rect class=\"c1\" width=\"9\" height=\"9\"/>", list.join(","), "fill:red;".repeat(110_000)))
        }
        // One declaration of 200,000 unitless numbers (45.6 s on 0f787bac, review RV1341-1).
        "numbers" => svg(&format!("<style>.x{{stroke-dasharray:{}}}</style><rect class=\"x\" width=\"9\" height=\"9\"/>", "1 ".repeat(200_000))),
        // One rule of 450,000 declarations.
        "declarations" => svg(&format!("<style>.x{{{}}}</style><rect class=\"x\" width=\"9\" height=\"9\"/>", "fill:red;".repeat(450_000))),
        // One style attribute of 450,000 declarations.
        _ => svg(&format!("<rect style=\"{}\" width=\"9\" height=\"9\"/>", "fill:red;".repeat(450_000))),
    }
}

#[test]
fn hostile_pages_finish_within_a_time_and_memory_budget() {
    // The review's page (50,000 texts, 3.6 MB) took 32 s and 650 MB; it is now refused. The
    // most texts a page may draw compile. One group of 4,990 texts used 190 times (260 KB)
    // took 610 MB before the parser's copies were counted (RV1206A2-22); it is refused too, also
    // when its id ends in a tab or a no-break space (613 MB, RV1331-1). One path of 3,000
    // vertices with a middle marker of 6,000 rects took 8.4 GB (RV1331-2); it is refused. 9,000
    // markers sharing an id took 1.36 GB, and 9,000 marker rules 1.18 GB (RV1331-5); both refused.
    // 200,000 style rules over 19,000 elements took more than 180 s (RV1331-7); refused at once.
    // A compound selector of 1.9 million parts, nine descendant steps over 250 nested groups, and
    // 450,000 declarations in one rule or one style attribute each took more than 180 s.
    let cases = [
        ("review", url_texts(50_000), false),
        ("bound", url_texts(deckcraft_svgdeck::MAX_SHAPES), true),
        ("uses", used_texts(4_990, 190), false),
        ("uses-tab", used_texts_ending("&#9;"), false),
        ("uses-nbsp", used_texts_ending("&#xA0;"), false),
        ("marker-mid", marked_vertices(), false),
        ("shared-id", shared_marker_id(), false),
        ("marker-rules", marker_rules(), false),
        ("style-rules", style_rules(), false),
        ("compound-selector", costly_style("compound"), false),
        ("descendant-selector", costly_style("descendants"), false),
        ("declarations", costly_style("declarations"), false),
        ("declarations-shared", costly_style("list"), false),
        ("declarations-numbers", costly_style("numbers"), false),
        ("style-attribute", costly_style("attribute"), false),
    ];
    for (name, page, compiles) in cases {
        let dir = temp_dir(name);
        std::fs::write(dir.join("p1.svg"), page).unwrap();
        let out = dir.join("out.pptx");
        let Some((o, peak, took)) = timed_pages(&dir, &out) else { return };
        assert!(peak <= CEILING, "{name}: peaked at {} MB", peak >> 20);
        assert!(took <= WALL, "{name}: took {took:?}");
        // Refused on its rule count, before any style is matched.
        if name == "style-rules" || name.contains("selector") || name.starts_with("declarations") || name == "style-attribute" {
            assert!(took < Duration::from_secs(1), "{name}: took {took:?}");
        }
        assert_eq!(o.status.success(), compiles, "{name}: {}", String::from_utf8_lossy(&o.stderr));
        assert_eq!(out.exists(), compiles, "{name}");
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(unix)]
#[test]
fn a_page_or_note_that_links_to_another_file_is_refused() {
    let page = svg(r##"<rect width="10" height="10" fill="#000000"/>"##);
    for linked in ["p1.svg", "p1.md"] {
        let dir = temp_dir(&format!("link-{linked}"));
        let secret = dir.join("elsewhere.txt");
        std::fs::write(&secret, &page).unwrap();
        if linked == "p1.md" {
            std::fs::write(dir.join("p1.svg"), &page).unwrap();
        }
        std::os::unix::fs::symlink(&secret, dir.join(linked)).unwrap();
        let out = dir.join("out.pptx");
        let o = Command::new(crate::deckcraft_cli()).arg("pages").arg(&dir).arg(&out).output().unwrap();
        assert_eq!(o.status.code(), Some(2), "{linked}: {}", String::from_utf8_lossy(&o.stderr));
        assert!(String::from_utf8_lossy(&o.stderr).contains(linked), "{}", String::from_utf8_lossy(&o.stderr));
        assert!(!out.exists());
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// The render service runs a tool with its input as one file in the run's folder and no standard
/// input, so the pages' JSON (the form `-` reads) can also be named as a `.json` file.
#[test]
fn the_pages_json_can_be_a_file_as_well_as_standard_input() {
    let dir = temp_dir("json-file");
    let json = serde_json::json!({ "pages": [{ "svg": svg(r##"<rect width="10" height="10" fill="#000000"/>"##), "notes": "Say this." }] });
    let input = dir.join("in.json");
    std::fs::write(&input, json.to_string()).unwrap();
    let out = dir.join("out.pptx");
    let o = Command::new(crate::deckcraft_cli()).arg("pages").arg(&input).arg(&out).output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(std::fs::read(&out).unwrap().starts_with(b"PK"));
    // A page that breaks the contract is still exit 2 with its words.
    std::fs::write(&input, serde_json::json!({ "pages": [{ "svg": "<svg>" }] }).to_string()).unwrap();
    let o = Command::new(crate::deckcraft_cli()).arg("pages").arg(&input).arg(dir.join("bad.pptx")).output().unwrap();
    assert_eq!(o.status.code(), Some(2), "{}", String::from_utf8_lossy(&o.stderr));
    let _ = std::fs::remove_dir_all(dir);
}
