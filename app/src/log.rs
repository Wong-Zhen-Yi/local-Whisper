//! A small warning log in `application.log`, rotated at 250 kB with one older copy kept.
//! Nothing is written until `init` names the file, so tests and the `--quit` path stay silent.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

const LIMIT: u64 = 250_000;
static FILE: OnceLock<Mutex<PathBuf>> = OnceLock::new();

pub fn init(path: PathBuf) {
    let _ = FILE.set(Mutex::new(path));
}

pub fn warn(message: &str) {
    write("WARNING", message);
}

pub fn error(message: &str) {
    write("ERROR", message);
}

fn write(level: &str, message: &str) {
    let Some(file) = FILE.get() else { return };
    let Ok(path) = file.lock() else { return };
    if fs::metadata(&*path).is_ok_and(|meta| meta.len() > LIMIT) {
        let _ = fs::rename(&*path, path.with_extension("log.1"));
    }
    if let Ok(mut output) = OpenOptions::new().create(true).append(true).open(&*path) {
        let _ = writeln!(output, "{} {level} {message}", utc_now());
    }
}

/// The current UTC time as `YYYY-MM-DDTHH:MM:SSZ`.
pub fn utc_now() -> String {
    let seconds = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_secs()) as i64;
    let (days, rest) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    // Civil-from-days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z", rest / 3600, rest % 3600 / 60, rest % 60)
}
