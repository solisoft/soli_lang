use super::{driver, Browser, BROWSER};
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static SEQUENCE: AtomicU64 = AtomicU64::new(0);
thread_local! {
    static DIR:RefCell<Option<PathBuf>>=const{RefCell::new(None)};
    static SHOT:RefCell<Option<Vec<u8>>>=const{RefCell::new(None)};
}

pub(super) fn begin(name: &str) {
    DIR.with(|d| *d.borrow_mut() = None);
    SHOT.with(|s| *s.borrow_mut() = None);
    NAME.with(|n| {
        *n.borrow_mut() = name
            .chars()
            .take(64)
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect()
    });
}
thread_local! {static NAME:RefCell<String>=const{RefCell::new(String::new())};}

pub(super) fn directory() -> Result<PathBuf, String> {
    DIR.with(|d| {
        let mut slot = d.borrow_mut();
        if let Some(dir) = slot.as_ref() {
            return Ok(dir.clone());
        }
        let parent = PathBuf::from("tmp/test-results");
        std::fs::create_dir_all(&parent).map_err(|e| e.to_string())?;
        let dir = parent.join(format!(
            "{}-{}-{}",
            NAME.with(|s| s.borrow().clone()),
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        *slot = Some(dir.clone());
        Ok(dir)
    })
}

pub(crate) fn capture_failure(message: &str) {
    if !super::ACTIVE.get() || SHOT.with(|s| s.borrow().is_some()) {
        return;
    }
    BROWSER.with(|cell| {
        if let Some(browser) = cell.borrow_mut().as_mut() {
            if let Err(e) = save_failure(browser, message) {
                eprintln!("browser artifacts: {e}");
            }
        }
    })
}
fn save_failure(browser: &mut Browser, message: &str) -> Result<(), String> {
    let dir = directory()?;
    eprintln!("Browser failure: {}", dir.display());
    let png = browser.screenshot()?;
    std::fs::write(dir.join("failure.png"), &png).map_err(|e| e.to_string())?;
    SHOT.with(|s| *s.borrow_mut() = Some(png));
    let info = serde_json::json!({"message":message,"engine":driver::engine(),"errors":browser.errors()?,
        "path":browser.evaluate("location.pathname").ok()});
    std::fs::write(dir.join("error.json"), info.to_string()).map_err(|e| e.to_string())
}
pub(crate) fn take_failure() -> Option<Vec<u8>> {
    SHOT.with(|s| s.borrow_mut().take())
}

pub(super) fn compare(browser: &mut Browser, name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.len() > 128
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    {
        return Err("snapshot name must contain only letters, digits, - or _".into());
    }
    let dir = PathBuf::from("tests/snapshots").join(driver::engine());
    let baseline = dir.join(format!("{name}.png"));
    let png = browser.screenshot()?;
    if driver::options().update_snapshots {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        std::fs::write(&baseline, png).map_err(|e| e.to_string())?;
        return Ok(());
    }
    let expected = std::fs::read(&baseline).map_err(|e| {
        format!(
            "{}: {e}. Create baselines with --update-snapshots",
            baseline.display()
        )
    })?;
    if expected == png {
        return Ok(());
    }
    let decode = |data: &[u8]| {
        let mut reader =
            image::ImageReader::with_format(std::io::Cursor::new(data), image::ImageFormat::Png);
        reader.limits(crate::interpreter::builtins::image::safe_image_limits());
        reader
            .decode()
            .map(|img| img.into_rgba8())
            .map_err(|e| e.to_string())
    };
    let reference = decode(&expected)?;
    let mut actual = decode(&png)?;
    let summary = if reference.dimensions() != actual.dimensions() {
        format!(
            "expected {:?}, got {:?}",
            reference.dimensions(),
            actual.dimensions()
        )
    } else {
        let mut changed = 0usize;
        for (pixel, original) in actual.pixels_mut().zip(reference.pixels()) {
            if pixel != original {
                changed += 1;
                *pixel = image::Rgba([255, 0, 100, 255]);
            } else {
                pixel[3] = 50;
            }
        }
        if changed == 0 {
            return Ok(());
        }
        actual
            .save(directory()?.join("diff.png"))
            .map_err(|e| e.to_string())?;
        format!("{changed} pixels differ")
    };
    let out = directory()?;
    std::fs::write(out.join("actual.png"), png).map_err(|e| e.to_string())?;
    std::fs::write(out.join("expected.png"), expected).map_err(|e| e.to_string())?;
    Err(format!(
        "{}: {summary}. See {}",
        baseline.display(),
        out.display()
    ))
}
