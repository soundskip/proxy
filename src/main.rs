use clap::{Args, Parser, Subcommand};
use serde::Deserialize;
use soundskip_proxy::{alternates, community, config, service, web};
use std::{path::PathBuf, sync::Arc};

#[derive(Parser)]
#[command(
    name = "soundskip-proxy",
    version,
    about = "Private, opt-in RSS audio processing; no automatic skips"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create a private configuration. Refuses to overwrite existing files.
    Init(Location),
    /// Serve private capability URLs; administration stays on the local CLI.
    Serve(Location),
    /// Serve RSS and print a private link to the local browser editor.
    Web {
        #[command(flatten)]
        location: Location,
        /// Loopback editor port. The default selects an available port.
        #[arg(long, default_value_t = 0)]
        port: u16,
    },
    /// Manage subscriptions while the service is stopped.
    Feed {
        #[command(subcommand)]
        command: FeedCommand,
    },
    /// Fetch registered feeds and prefetch original enclosures.
    Refresh(Location),
    /// Show counts, or local episode IDs and exact original digests.
    Status {
        #[command(flatten)]
        location: Location,
        #[arg(long)]
        feed: Option<String>,
    },
    /// Decode an original WAV preview on the exact approval sample clock.
    #[command(name = "preview-original", alias = "preview")]
    Preview {
        #[command(flatten)]
        episode: Episode,
        #[arg(long)]
        output: PathBuf,
    },
    /// Export exact original bytes for encoded-clock community marking.
    ExportOriginal {
        #[command(flatten)]
        episode: Episode,
        #[arg(long)]
        output: PathBuf,
    },
    /// Render an edited-join preview without changing any feed or media URL.
    PreviewEdit {
        #[command(flatten)]
        episode: Episode,
        #[arg(long)]
        approval_file: PathBuf,
        #[arg(long)]
        output: PathBuf,
    },
    /// Show fresh community proposals for an explicitly public subscription.
    Candidates(Episode),
    /// Approve exact-digest, decoded-clock cuts from a private JSON file.
    Approve {
        #[command(flatten)]
        episode: Episode,
        #[arg(long)]
        approval_file: PathBuf,
    },
    /// Publish a new intact-original version; old media URLs do not change.
    Restore(Episode),
    /// Apply configured disposable cache retention.
    Prune(Location),
    /// Review and explicitly contribute community evidence using the local SDK.
    Community(community::CommunityArgs),
    /// Compare local recordings with known ad fills without making edits.
    Alternates(alternates::AlternateArgs),
}

#[derive(Args)]
struct Location {
    #[arg(long)]
    config: PathBuf,
}

#[derive(Args)]
struct Episode {
    #[command(flatten)]
    location: Location,
    #[arg(long)]
    feed: String,
    #[arg(long)]
    episode: String,
}

#[derive(Subcommand)]
enum FeedCommand {
    /// Read URL and optional authorization from a private JSON source file.
    Add {
        #[command(flatten)]
        location: Location,
        #[arg(long)]
        source_file: PathBuf,
    },
    /// Print subscription URLs (capability secrets); do not share the output.
    List(Location),
    /// Revoke all URLs for one subscription.
    Remove {
        #[command(flatten)]
        location: Location,
        #[arg(long)]
        feed: String,
    },
    /// Revoke the previous feed capability and print the new subscription URL.
    Rotate {
        #[command(flatten)]
        location: Location,
        #[arg(long)]
        feed: String,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Source {
    url: String,
    #[serde(default)]
    authorization: Option<String>,
    #[serde(default)]
    public: bool,
}

fn open(location: &Location) -> Result<Arc<service::Engine>, String> {
    let settings = config::load(&location.config).map_err(|e| e.to_string())?;
    service::Engine::open(settings, Arc::new(service::Network))
        .map(Arc::new)
        .map_err(|e| e.to_string())
}

fn print_json(value: &impl serde::Serialize) -> Result<(), String> {
    println!(
        "{}",
        serde_json::to_string_pretty(value).map_err(|_| "output unavailable")?
    );
    Ok(())
}

fn feed_command(command: FeedCommand) -> Result<(), String> {
    let location = match &command {
        FeedCommand::Add { location, .. }
        | FeedCommand::Remove { location, .. }
        | FeedCommand::Rotate { location, .. }
        | FeedCommand::List(location) => location,
    };
    let engine = open(location)?;
    let config_path = location.config.clone();
    let mut settings = engine.config.clone();
    let mut selected = None;
    match command {
        FeedCommand::Add { source_file, .. } => {
            let source: Source = config::read_private(&source_file).map_err(|e| e.to_string())?;
            let id = config::token().map_err(|e| e.to_string())?;
            settings.feeds.push(config::FeedConfig {
                id: id.clone(),
                capability: config::token().map_err(|e| e.to_string())?,
                url: source.url,
                authorization: source.authorization,
                public: source.public,
            });
            selected = Some(id);
        }
        FeedCommand::List(_) => {
            for feed in &settings.feeds {
                println!(
                    "{} {}",
                    feed.id,
                    settings
                        .public_base
                        .join(&format!("/feeds/{}/{}.xml", feed.capability, feed.id,))
                        .map_err(|_| "configuration unavailable")?
                );
            }
            return Ok(());
        }
        FeedCommand::Remove { feed, .. } => {
            let before = settings.feeds.len();
            settings.feeds.retain(|f| f.id != feed);
            if before == settings.feeds.len() {
                return Err("unknown subscription".into());
            }
            engine.forget(&feed).map_err(|e| e.to_string())?;
        }
        FeedCommand::Rotate { feed, .. } => {
            let entry = settings
                .feeds
                .iter_mut()
                .find(|f| f.id == feed)
                .ok_or("unknown subscription")?;
            entry.capability = config::token().map_err(|e| e.to_string())?;
            selected = Some(feed);
        }
    }
    config::save(&config_path, &settings).map_err(|e| e.to_string())?;
    if let Some(id) = selected {
        let feed = settings
            .feeds
            .iter()
            .find(|f| f.id == id)
            .ok_or("unknown subscription")?;
        println!(
            "{} {}",
            id,
            settings
                .public_base
                .join(&format!("/feeds/{}/{}.xml", feed.capability, id,))
                .map_err(|_| "configuration unavailable")?
        );
    }
    Ok(())
}

fn run(command: Command) -> Result<(), String> {
    match command {
        Command::Init(location) => {
            if location
                .config
                .try_exists()
                .map_err(|_| "configuration unavailable")?
            {
                return Err("configuration already exists".into());
            }
            let settings = config::Config::new(&location.config).map_err(|e| e.to_string())?;
            config::save(&location.config, &settings).map_err(|e| e.to_string())?;
            println!("configuration created");
            Ok(())
        }
        Command::Serve(location) => service::serve(open(&location)?).map_err(|e| e.to_string()),
        Command::Web { location, port } => {
            web::serve(location.config, port).map_err(|e| e.to_string())
        }
        Command::Feed { command } => feed_command(command),
        Command::Refresh(location) => {
            let engine = open(&location)?;
            let refreshed = engine.refresh().map_err(|e| e.to_string())?;
            let prefetched = engine.prefetch().map_err(|e| e.to_string())?;
            print_json(&serde_json::json!({"refreshed":refreshed,"prefetched":prefetched}))
        }
        Command::Status { location, feed } => {
            let engine = open(&location)?;
            if let Some(id) = feed {
                print_json(&engine.episodes(&id).map_err(|e| e.to_string())?)
            } else {
                print_json(&engine.status().map_err(|e| e.to_string())?)
            }
        }
        Command::Preview { episode, output } => {
            let engine = open(&episode.location)?;
            print_json(
                &engine
                    .preview(&episode.feed, &episode.episode, &output)
                    .map_err(|e| e.to_string())?,
            )
        }
        Command::ExportOriginal { episode, output } => {
            let digest = open(&episode.location)?
                .export_original(&episode.feed, &episode.episode, &output)
                .map_err(|e| e.to_string())?;
            print_json(&serde_json::json!({"digest":digest}))
        }
        Command::PreviewEdit {
            episode,
            approval_file,
            output,
        } => {
            let approval = config::read_private(&approval_file).map_err(|e| e.to_string())?;
            open(&episode.location)?
                .preview_edit(&episode.feed, &episode.episode, approval, &output)
                .map_err(|e| e.to_string())
        }
        Command::Candidates(episode) => {
            let engine = open(&episode.location)?;
            print_json(
                &engine
                    .candidates(&episode.feed, &episode.episode)
                    .map_err(|e| e.to_string())?,
            )
        }
        Command::Approve {
            episode,
            approval_file,
        } => {
            let approval = config::read_private(&approval_file).map_err(|e| e.to_string())?;
            open(&episode.location)?
                .approve(&episode.feed, &episode.episode, approval)
                .map_err(|e| e.to_string())
        }
        Command::Restore(episode) => open(&episode.location)?
            .restore(&episode.feed, &episode.episode)
            .map_err(|e| e.to_string()),
        Command::Prune(location) => open(&location)?.prune().map_err(|e| e.to_string()),
        Command::Community(args) => community::run(args).map_err(|e| e.to_string()),
        Command::Alternates(args) => alternates::run(args).map_err(|e| e.to_string()),
    }
}

fn main() {
    if let Err(error) = run(Cli::parse().command) {
        eprintln!("error: {error}");
        std::process::exit(1);
    }
}
