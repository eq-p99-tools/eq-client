//! Keep the expensive test kinds visible as the workspace grows.
#[path = "../test_support/sources.rs"]
mod sources;

use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Default, PartialEq)]
struct Counts {
    apps: usize,
    sleeps: usize,
    ignored: usize,
    deep: usize,
}

const CEILINGS: Counts = Counts {
    apps: 273,
    sleeps: 14,
    // Includes the opt-in Windows card count, which needs real hardware.
    ignored: 123,
    deep: 0,
};

/// Count sleeps in inline test modules and test functions, skipping production
/// functions in the same file. A closing brace at the item's indent ends it.
fn inline_sleeps(text: &str) -> usize {
    let mut pending = false;
    let mut indent = None;
    let mut count = 0;
    for line in text.lines() {
        let code = line.trim_start();
        let column = line.len() - code.len();
        if code.is_empty() || code.starts_with("//") {
            continue;
        }
        if indent.is_none() {
            if code.starts_with("#[cfg(test)]") || code.starts_with("#[test]") {
                pending = true;
            }
            if !pending {
                continue;
            }
            if code.contains('{') {
                indent = Some(column);
                pending = false;
            } else if code.ends_with(';') {
                pending = false;
            }
        }
        if let Some(start) = indent {
            count += code.matches("thread::sleep").count();
            if column == start
                && (code.starts_with('}') || code.ends_with('}') && code.contains('{'))
            {
                indent = None;
            }
        }
    }
    count
}

impl Counts {
    fn add(&mut self, path: &Path, source: &str) {
        let text = source.replace("\r\n", "\n");
        let parts: Vec<_> = path.iter().map(|part| part.to_string_lossy()).collect();
        let folder = parts
            .iter()
            .position(|part| part == "tests" || part.ends_with("_tests"));
        let test_path = folder.is_some()
            || parts.iter().any(|part| {
                part == "tests.rs"
                    || part.ends_with("_tests.rs")
                    || part.contains("probe")
                    || part.contains("capture")
            });
        // A test can build its App in a helper with no test attribute or test path.
        if text.contains("App::new()") || text.contains("testing::app()") {
            self.apps += 1;
        }
        self.sleeps += if test_path {
            text.lines()
                .filter(|line| !line.trim_start().starts_with("//"))
                .map(|line| line.matches("thread::sleep").count())
                .sum::<usize>()
        } else {
            inline_sleeps(&text)
        };
        self.ignored += text
            .lines()
            .filter(|line| line.trim_start().starts_with("#[ignore"))
            .count();
        // Paths start at crates/ or apps/. Also catch a nested test folder
        // under a shallow module that would otherwise escape the depth limit.
        if test_path && (parts.len() >= 7 || folder.is_some_and(|at| parts.len() > at + 2)) {
            self.deep += 1;
        }
    }
}

#[test]
fn slow_test_kinds_stay_within_their_ceilings() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut counts = Counts::default();
    sources::visit(&root, &["crates", "apps"], |path, source| {
        if path != Path::new("crates/eq-client-assets/tests/test_kinds.rs") {
            counts.add(path, source);
        }
    })
    .unwrap();
    let mut over = Vec::new();
    let mut under = Vec::new();
    for (name, actual, ceiling) in [
        ("source files building an App", counts.apps, CEILINGS.apps),
        ("test and probe sleeps", counts.sleeps, CEILINGS.sleeps),
        ("ignored tests", counts.ignored, CEILINGS.ignored),
        ("deep test files", counts.deep, CEILINGS.deep),
    ] {
        let report = format!("{name}: {actual} (ceiling {ceiling})");
        if actual > ceiling {
            over.push(report);
        } else if actual < ceiling {
            under.push(report);
        }
    }
    if !under.is_empty() {
        println!("under their ceilings (lower these): {under:?}");
    }
    assert!(
        over.is_empty(),
        "test kinds grew past their ceilings; fix the code or raise the ceiling in \
         tests/test_kinds.rs in the same change:\n{}\nunder their ceilings (lower these): {under:?}",
        over.join("\n")
    );
}

#[test]
fn counts_test_kinds_with_both_line_endings() {
    let sample = "fn client() { thread::sleep(wait); }\n\
                  #[cfg(test)]\nmod tests {\n    #[test]\n    #[ignore = \"requires a GPU\"]\n    \
                  fn check() { App::new(); App::new(); thread::sleep(wait); }\n}\n\
                  fn after() { thread::sleep(wait); }\n";
    for source in [sample.to_owned(), sample.replace('\n', "\r\n")] {
        let mut counts = Counts::default();
        counts.add(Path::new("crates/a/src/view.rs"), &source);
        counts.add(Path::new("crates/a/src/view/tests/topic.rs"), "App::new();");
        counts.add(
            Path::new("crates/a/src/view_tests/child/nested.rs"),
            "thread::sleep(wait);",
        );
        counts.add(
            Path::new("apps/b/src/hud/view/tests/topic.rs"),
            "#[ignore]\n",
        );
        counts.add(Path::new("crates/a/src/capture.rs"), "thread::sleep(wait);");
        counts.add(
            Path::new("crates/a/src/gpu_probe.rs"),
            "// thread::sleep(wait);\nthread::sleep(wait);",
        );
        counts.add(
            Path::new("apps/b/src/client.rs"),
            "App::new(); thread::sleep(wait);",
        );
        counts.add(
            Path::new("crates/a/src/chat/tests.rs"),
            "let mut app = crate::testing::app();",
        );
        counts.add(
            Path::new("crates/a/src/lib.rs"),
            "#[cfg(test)]\nmod testing { fn app() { App::new(); } }",
        );
        counts.add(Path::new("crates/a/src/replay/stage.rs"), "App::new();");
        assert_eq!(
            counts,
            Counts {
                apps: 6,
                sleeps: 4,
                ignored: 2,
                deep: 2
            }
        );
    }
}

#[test]
fn walks_source_target_modules_but_skips_package_build_outputs() {
    let root = std::env::temp_dir().join(format!(
        "eq-source-walker-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let expected = [
        "apps/client/src/main.rs",
        "crates/eq-client-render/src/map/target/tests.rs",
        "crates/eq-client-render/src/target/marker.rs",
        "crates/eq-client-render/src/target/tests.rs",
    ];
    for relative in expected.into_iter().chain([
        "target/debug/build/generated.rs",
        "crates/eq-client-render/target/debug/build/generated.rs",
    ]) {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "// Rust source\n").unwrap();
    }
    fs::write(root.join("Cargo.toml"), "[workspace]\n").unwrap();
    fs::write(
        root.join("crates/eq-client-render/Cargo.toml"),
        "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\n",
    )
    .unwrap();
    let mut actual = Vec::new();
    sources::visit(&root, &[""], |path, _| actual.push(path.to_path_buf())).unwrap();

    // One good subtree cannot mask a missing root or an unreadable source.
    let missing = sources::visit(&root, &["apps", "missing"], |_, _| {});
    fs::write(root.join(expected[0]), [0xff]).unwrap();
    let invalid = sources::visit(&root, &["apps"], |_, _| {});
    actual.sort();
    fs::remove_dir_all(&root).unwrap();
    assert_eq!(actual, expected.map(PathBuf::from));
    assert_eq!(missing.unwrap_err().kind(), std::io::ErrorKind::NotFound);
    assert_eq!(invalid.unwrap_err().kind(), std::io::ErrorKind::InvalidData);
}
