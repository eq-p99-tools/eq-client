//! A process of its own for the panic hook and the crash folder.
use std::{
    fs,
    panic::catch_unwind,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

static SEARCH: AtomicBool = AtomicBool::new(false);
static FORWARDED: AtomicUsize = AtomicUsize::new(0);

fn first_place() {
    panic!("first failure");
}

#[test]
fn caught_searches_warn_once_per_place_without_spending_a_crash_report() {
    let root = std::env::temp_dir().join(format!("eq-caught-search-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    eq_client_crash::configure(&root, "test build", None);
    let reports = root.join(eq_client_crash::FOLDER);
    let log = root.join("events.txt");
    let writer = Mutex::new(fs::File::create(&log).unwrap());
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_writer(writer)
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    let original = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {
        FORWARDED.fetch_add(1, Ordering::Relaxed);
    }));
    eq_client_crash::install_panic_hook(|| SEARCH.load(Ordering::Relaxed));
    SEARCH.store(true, Ordering::Relaxed);
    for _ in 0..3 {
        let _ = catch_unwind(first_place);
        let _ = catch_unwind(|| panic!("second failure"));
    }
    SEARCH.store(false, Ordering::Relaxed);
    let forwarded = FORWARDED.load(Ordering::Relaxed);
    let had_report = reports.exists()
        && fs::read_dir(&reports)
            .unwrap()
            .flatten()
            .any(|file| file.file_name().to_string_lossy().contains("-panic"));
    // The very same place outside the guarded query still needs a report.
    let _ = catch_unwind(first_place);
    std::panic::set_hook(original);
    let text = fs::read_to_string(&log).unwrap();
    let real = fs::read_dir(&reports)
        .unwrap()
        .flatten()
        .filter(|file| file.file_name().to_string_lossy().contains("-panic"))
        .count();
    drop(guard);
    fs::remove_dir_all(root).unwrap();
    assert_eq!(forwarded, 0);
    assert!(!had_report);
    assert_eq!(FORWARDED.load(Ordering::Relaxed), 1);
    assert_eq!(real, 1);
    assert_eq!(text.matches("The client panicked").count(), 1);
    assert_eq!(text.matches("The client continued").count(), 2);
    assert!(!text.contains("second failure"));
}
