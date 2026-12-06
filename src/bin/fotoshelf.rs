use fotoshelf_core::geopack;
use fotoshelf_core::organizer::{self, OrganizeOptions};
use std::collections::HashMap;
use std::env;
use std::path::Path;
use std::process;

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Help,
    Version,
    Geopack,
    Scan {
        source_dir: String,
        include_live_clips: bool,
    },
    Organize {
        source_dir: String,
        dest_dir: String,
        opts: OrganizeArgs,
    },
    Sha256 {
        file: String,
    },
}

#[derive(Debug, PartialEq, Eq)]
struct OrganizeArgs {
    dry_run: bool,
    location: bool,
    en: bool,
    ymd: bool,
    keep_original: bool,
    include_live_clips: bool,
}

fn help_text() -> &'static str {
    concat!(
        "fotoshelf-core (MIT) — Copy-only, zero-network photo & video organizer\n",
        "Official Windows GUI + iPhone/iCloud suite: https://fotoshelf.com\n\n",
        "USAGE:\n",
        "  fotoshelf geopack\n",
        "  fotoshelf scan <source_dir> [--include-live-clips]\n",
        "  fotoshelf organize <source_dir> <dest_dir> [OPTIONS]\n",
        "  fotoshelf sha256 <file>\n\n",
        "ORGANIZE OPTIONS:\n",
        "  --dry-run             Simulate and count without writing destination files\n",
        "  --location            Create zero-extra-space offline city hardlink views (NTFS/APFS)\n",
        "  --en                  Use English destination folders (Photos/, Videos/, By_Location/)\n",
        "  --ymd                 Use YYYY/YYYY-MM/YYYY-MM-DD layout instead of YYYY/YYYY-MM\n",
        "  --keep-original       Preserve original filenames instead of YYYYMMDD_Device_N\n",
        "  --include-live-clips  Include Live Photo companion .mov/.mp4 clips\n",
        "  -h, --help            Print help\n",
        "  -V, --version         Print version\n"
    )
}

fn parse_args<I>(args: I) -> Result<Command, String>
where
    I: IntoIterator<Item = String>,
{
    let raw: Vec<String> = args.into_iter().collect();
    if raw.is_empty() {
        return Ok(Command::Help);
    }
    let sub = raw[0].as_str();
    match sub {
        "-h" | "--help" | "help" => Ok(Command::Help),
        "-V" | "--version" | "version" => Ok(Command::Version),
        "geopack" => {
            if raw.len() > 1 {
                return Err(format!("Unexpected argument for geopack: {}", raw[1]));
            }
            Ok(Command::Geopack)
        }
        "sha256" => {
            if raw.len() != 2 {
                return Err("Usage: fotoshelf sha256 <file>".to_string());
            }
            Ok(Command::Sha256 {
                file: raw[1].clone(),
            })
        }
        "scan" => {
            let mut source_dir: Option<String> = None;
            let mut include_live_clips = false;
            for arg in raw.iter().skip(1) {
                match arg.as_str() {
                    "--include-live-clips" => include_live_clips = true,
                    "-h" | "--help" => return Ok(Command::Help),
                    s if s.starts_with('-') => return Err(format!("Unknown scan flag: {s}")),
                    _ if source_dir.is_none() => source_dir = Some(arg.clone()),
                    _ => return Err(format!("Unexpected argument: {arg}")),
                }
            }
            let src = source_dir.ok_or_else(|| "Usage: fotoshelf scan <source_dir>".to_string())?;
            Ok(Command::Scan {
                source_dir: src,
                include_live_clips,
            })
        }
        "organize" => {
            let mut positional: Vec<String> = Vec::new();
            let mut opts = OrganizeArgs {
                dry_run: false,
                location: false,
                en: false,
                ymd: false,
                keep_original: false,
                include_live_clips: false,
            };
            for arg in raw.iter().skip(1) {
                match arg.as_str() {
                    "--dry-run" => opts.dry_run = true,
                    "--location" => opts.location = true,
                    "--en" => opts.en = true,
                    "--ymd" => opts.ymd = true,
                    "--keep-original" => opts.keep_original = true,
                    "--include-live-clips" => opts.include_live_clips = true,
                    "-h" | "--help" => return Ok(Command::Help),
                    s if s.starts_with('-') => return Err(format!("Unknown organize flag: {s}")),
                    _ => positional.push(arg.clone()),
                }
            }
            if positional.len() != 2 {
                return Err("Usage: fotoshelf organize <source_dir> <dest_dir> [OPTIONS]".to_string());
            }
            Ok(Command::Organize {
                source_dir: positional[0].clone(),
                dest_dir: positional[1].clone(),
                opts,
            })
        }
        other => Err(format!("Unknown subcommand: {other}\nRun `fotoshelf --help` for usage.")),
    }
}

fn to_organize_options(args: &OrganizeArgs) -> OrganizeOptions {
    OrganizeOptions {
        prefer_zh: !args.en,
        date_layout: if args.ymd {
            "ymd".to_string()
        } else {
            "ym".to_string()
        },
        naming_mode: if args.keep_original {
            "keep_original".to_string()
        } else {
            "date_device".to_string()
        },
        skip_live_clips: !args.include_live_clips,
        dry_run: args.dry_run,
        group_by_location: args.location,
        group_by_album: false,
        hardlink_from_source: false,
    }
}

fn run(cmd: Command) -> Result<(), String> {
    match cmd {
        Command::Help => {
            print!("{}", help_text());
            Ok(())
        }
        Command::Version => {
            println!("fotoshelf-core {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Command::Geopack => {
            let info = geopack::active_pack_info();
            println!("Version:     {}", info.version);
            println!("Source:      {}", info.source);
            println!("Cities:      {}", info.city_count);
            println!("Countries:   {}", info.country_count);
            println!("Regions:     {}", info.admin1_count);
            println!("Languages:   {}", info.langs.join(", "));
            println!("Attribution: {}", info.attribution);
            Ok(())
        }
        Command::Sha256 { file } => {
            let digest = organizer::compute_sha256_file(Path::new(&file))?;
            println!("{digest}  {file}");
            Ok(())
        }
        Command::Scan {
            source_dir,
            include_live_clips,
        } => {
            let preview =
                organizer::scan_local_folder(Path::new(&source_dir), !include_live_clips)?;
            println!("Source:       {}", preview.source_dir);
            println!("Total Media:  {}", preview.total_media);
            println!("Photos:       {}", preview.photos_count);
            println!("Videos:       {}", preview.videos_count);
            println!("Live Skipped: {}", preview.live_clips_skipped);
            println!("Total Bytes:  {}", preview.total_bytes);
            println!(
                "GPS Samples:  {}/{} checked",
                preview.gps_sampled_hits, preview.gps_sampled_checked
            );
            for sample in preview.sample_files.iter().take(5) {
                println!("  Sample: {sample}");
            }
            Ok(())
        }
        Command::Organize {
            source_dir,
            dest_dir,
            opts,
        } => {
            let options = to_organize_options(&opts);
            let res = organizer::organize_with_options(
                Path::new(&source_dir),
                Path::new(&dest_dir),
                &options,
                &HashMap::new(),
                |_, _, _| {},
            )?;
            println!("Dry Run:      {}", res.dry_run);
            println!("Scanned:      {}", res.total_scanned);
            println!("New Photos:   {}", res.new_photos);
            println!("New Videos:   {}", res.new_videos);
            println!("Duplicates:   {}", res.skipped_duplicates);
            println!("Live Skipped: {}", res.skipped_live_clips);
            println!("City Links:   {}", res.location_links);
            println!("Errors:       {}", res.errors);
            println!("Photo Dir:    {}", res.photo_dir);
            println!("Video Dir:    {}", res.video_dir);
            Ok(())
        }
    }
}

fn main() {
    let parsed = match parse_args(env::args().skip(1)) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}");
            process::exit(2);
        }
    };
    if let Err(e) = run(parsed) {
        eprintln!("error: {e}");
        process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cli_subcommands_and_enforces_copy_only_source() {
        let cmd = parse_args(
            [
                "organize",
                "C:/PhotosIn",
                "D:/ArchiveOut",
                "--dry-run",
                "--location",
                "--en",
                "--ymd",
                "--keep-original",
            ]
            .into_iter()
            .map(String::from),
        )
        .unwrap();

        match cmd {
            Command::Organize {
                source_dir,
                dest_dir,
                opts,
            } => {
                assert_eq!(source_dir, "C:/PhotosIn");
                assert_eq!(dest_dir, "D:/ArchiveOut");
                let options = to_organize_options(&opts);
                assert!(!options.prefer_zh);
                assert_eq!(options.date_layout, "ymd");
                assert_eq!(options.naming_mode, "keep_original");
                assert!(options.dry_run);
                assert!(options.group_by_location);
                assert!(!options.group_by_album);
                assert!(!options.hardlink_from_source);
            }
            other => panic!("unexpected parsed command: {other:?}"),
        }
    }
}
