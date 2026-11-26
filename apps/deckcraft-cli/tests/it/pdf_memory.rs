//! UPS-15: exporting a hostile slide to PDF stays under a memory ceiling. The slide is the largest
//! PowerPoint allows (56 in square) with twenty full-slide shapes, each with a blurred shadow,
//! glow and soft edges. Drawn as one print-resolution picture its blurred layers took 4 GB; as
//! vectors, with each blurred piece drawn on its own, it takes tens of megabytes.
//!
//! The peak is read with the system's `time` (`-l` on macOS, `-v` with GNU time); where neither
//! is there, the test has nothing to measure with and returns.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Most resident memory the export may take, in bytes.
const CEILING: u64 = 256 << 20;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("deckcraft-cli-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Peak resident memory of `deckcraft-cli args`, in bytes, or `None` without a `time` that reports it.
fn peak_rss(args: &[&str]) -> Option<u64> {
    let (flag, unit) = if cfg!(target_os = "macos") { ("-l", 1) } else { ("-v", 1024) };
    let out = Command::new("/usr/bin/time").arg(flag).arg(crate::deckcraft_cli()).args(args).output().ok()?;
    assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    let err = String::from_utf8_lossy(&out.stderr);
    let line = err.lines().find(|l| l.to_ascii_lowercase().contains("maximum resident set size"))?;
    let n: u64 = line.split(|c: char| !c.is_ascii_digit()).rfind(|s| !s.is_empty())?.parse().ok()?;
    Some(n * unit)
}

fn hostile_deck(dir: &Path) -> PathBuf {
    let mut lines = vec![r#"file.new={"size":[4032,4032],"blank":true}"#.to_string(), "slide.new={}".to_string()];
    for i in 0..20 {
        let o = i * 10;
        let side = 4032 - 2 * o;
        lines.push(format!(r#"shape.insert={{"preset":"roundRect","rect":[{o},{o},{side},{side}],"text":"{}"}}"#, "hostile text ".repeat(20)));
        lines.push(r##"shape.effects={"shadow":"outer","glow":{"color":"#FF0000","radius":40},"softEdges":20}"##.to_string());
    }
    let script = dir.join("hostile.txt");
    std::fs::write(&script, lines.join("\n")).unwrap();
    let deck = dir.join("hostile.pptx");
    let out = Command::new(crate::deckcraft_cli()).arg("run").arg("--cmd-file").arg(&script).arg("--save").arg(&deck).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    deck
}

#[test]
fn a_hostile_slide_exports_to_pdf_under_a_memory_ceiling() {
    let dir = temp_dir("pdf-memory");
    let deck = hostile_deck(&dir);
    let pdf = dir.join("hostile.pdf");
    let Some(peak) = peak_rss(&["run", "--in", deck.to_str().unwrap(), "--export", pdf.to_str().unwrap(), "--export-params", r#"{"dpi":600}"#])
    else {
        return;
    };
    assert!(std::fs::read(&pdf).unwrap().starts_with(b"%PDF-"));
    assert!(peak <= CEILING, "the export peaked at {} MB", peak >> 20);
    let _ = std::fs::remove_dir_all(dir);
}
