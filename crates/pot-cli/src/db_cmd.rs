//! `pot db` — MediaDB management (recent files, resume points, bookmarks,
//! playlists and watch statistics).

use crate::ui::format_time;
use pot_db::{default_path, MediaDb};

const USAGE: &str = "\
usage: pot db <COMMAND>

  recent [N]                    recently played files (default 20)
  resume <FILE>                 print the saved resume position
  clear-resume <FILE>           forget the resume position
  bookmark <FILE> <TIME> [TEXT] add a bookmark (TIME = seconds, MM:SS, HH:MM:SS)
  bookmarks <FILE>              list bookmarks for a file
  remove-bookmark <ID>          delete a bookmark by ID
  playlists                     list playlists
  playlist <NAME>               list the items of a playlist
  playlist-add <NAME> <FILE>... append files to a playlist
  stats                         watch time per day and totals
  path                          print the database location
";

pub fn run(args: &[String]) -> Result<(), String> {
    let Some(cmd) = args.first().map(String::as_str) else {
        print!("{USAGE}");
        return Ok(());
    };
    let db = MediaDb::open_default()?;
    match cmd {
        "path" => println!("{}", default_path()?.display()),
        "recent" => {
            let limit = args
                .get(1)
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(20);
            let rows = db.recent(limit)?;
            if rows.is_empty() {
                println!("(no recent files)");
            }
            for row in rows {
                let resume = if row.position_ms > 0 {
                    format!(
                        "  resume {} / {}",
                        format_time(row.position_ms),
                        format_time(row.duration_ms)
                    )
                } else if row.finished {
                    "  finished".to_string()
                } else {
                    String::new()
                };
                println!(
                    "{:<20}  {:>3} play(s)  {}{}",
                    row.title, row.play_count, row.path, resume
                );
            }
        }
        "resume" => {
            let Some(path) = args.get(1) else {
                return Err("usage: pot db resume <FILE>".into());
            };
            match db.resume_for(path)? {
                Some(ms) => println!("{}", format_time(ms)),
                None => println!("(no resume position)"),
            }
        }
        "clear-resume" => {
            let Some(path) = args.get(1) else {
                return Err("usage: pot db clear-resume <FILE>".into());
            };
            db.clear_resume(path)?;
            println!("cleared resume position for {path}");
        }
        "bookmark" => {
            let Some(path) = args.get(1) else {
                return Err("usage: pot db bookmark <FILE> <TIME> [TEXT]".into());
            };
            let Some(time) = args.get(2) else {
                return Err("usage: pot db bookmark <FILE> <TIME> [TEXT]".into());
            };
            let ms = parse_time(time)?;
            let label = args.get(3).map(String::as_str).unwrap_or("");
            let id = db.add_bookmark(path, ms, label)?;
            println!("bookmark #{id} at {} ({})", format_time(ms), path);
        }
        "bookmarks" => {
            let Some(path) = args.get(1) else {
                return Err("usage: pot db bookmarks <FILE>".into());
            };
            let rows = db.bookmarks(path)?;
            if rows.is_empty() {
                println!("(no bookmarks)");
            }
            for row in rows {
                println!(
                    "#{:<4} {:<10} {}",
                    row.id,
                    format_time(row.position_ms),
                    row.label
                );
            }
        }
        "remove-bookmark" => {
            let Some(id) = args.get(1).and_then(|s| s.parse::<i64>().ok()) else {
                return Err("usage: pot db remove-bookmark <ID>".into());
            };
            if db.remove_bookmark(id)? {
                println!("removed bookmark #{id}");
            } else {
                println!("no bookmark #{id}");
            }
        }
        "playlists" => {
            let rows = db.playlists()?;
            if rows.is_empty() {
                println!("(no playlists)");
            }
            for row in rows {
                println!("{:<24} {} item(s)", row.name, row.items);
            }
        }
        "playlist" => {
            let Some(name) = args.get(1) else {
                return Err("usage: pot db playlist <NAME>".into());
            };
            for item in db.playlist_items(name)? {
                println!("{item}");
            }
        }
        "playlist-add" => {
            let Some(name) = args.get(1) else {
                return Err("usage: pot db playlist-add <NAME> <FILE>...".into());
            };
            if args.len() < 3 {
                return Err("usage: pot db playlist-add <NAME> <FILE>...".into());
            }
            for path in &args[2..] {
                db.add_to_playlist(name, path)?;
            }
            println!("added {} file(s) to playlist `{name}`", args.len() - 2);
        }
        "stats" => {
            let rows = db.stats()?;
            if rows.is_empty() {
                println!("(no watch history)");
            }
            for row in rows {
                println!(
                    "{}  {:>8}  {} play(s)",
                    row.day,
                    format_time(row.seconds * 1000),
                    row.plays
                );
            }
            println!(
                "total: {} across {} file(s)",
                format_time(db.total_watch_seconds()? * 1000),
                db.file_count()?
            );
        }
        "help" | "--help" | "-h" => print!("{USAGE}"),
        other => return Err(format!("unknown db command `{other}`\n\n{USAGE}")),
    }
    Ok(())
}

/// Accepts plain seconds, `MM:SS`, or `HH:MM:SS` (also `123ms`).
fn parse_time(text: &str) -> Result<u64, String> {
    let text = text.trim();
    if let Some(ms) = text.strip_suffix("ms") {
        return ms
            .trim()
            .parse::<u64>()
            .map_err(|_| format!("invalid time `{text}`"));
    }
    let parts: Vec<&str> = text.split(':').collect();
    let nums: Result<Vec<u64>, _> = parts.iter().map(|p| p.trim().parse::<u64>()).collect();
    let nums = nums.map_err(|_| format!("invalid time `{text}`"))?;
    match nums.as_slice() {
        [s] => Ok(s * 1000),
        [m, s] if *s < 60 => Ok(m * 60_000 + s * 1000),
        [h, m, s] if *m < 60 && *s < 60 => Ok(h * 3_600_000 + m * 60_000 + s * 1000),
        _ => Err(format!("invalid time `{text}`")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_clock_times() {
        assert_eq!(parse_time("90").unwrap(), 90_000);
        assert_eq!(parse_time("1:30").unwrap(), 90_000);
        assert_eq!(parse_time("1:02:03").unwrap(), 3_723_000);
        assert_eq!(parse_time("250ms").unwrap(), 250);
        assert!(parse_time("1:99").is_err());
    }
}
