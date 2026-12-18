//! Binary entry point: serve the app. Settings layer, lowest precedence
//! first: built-in defaults, config file beside the executable
//! (`serious-tavern.env`), `ST_`-prefixed environment variables, CLI flags.

use serious_tavern::cli;
use serious_tavern::config::Settings;
use serious_tavern::create_app;
use serious_tavern::llm::{LlmConfig, LlmConfigError};
use serious_tavern::mcp::{McpConfigError, McpServersConfig};

const HELP: &str = "\
serious-tavern

Options:
  --app-name <name>  Application name
  --debug            Enable debug mode
  --host <addr>      Bind address (default 127.0.0.1)
  --port <port>      Bind port (default 8000)
  --models-config <path>  LLM models.toml path (default: beside executable)
  --store <path>     Game store path (env ST_STORE_PATH; no default)
  --mcp-config <path>  MCP servers.toml path (default: beside executable)
  -h, --help         Show this help

Settings also load from serious-tavern.env beside the executable and from
ST_-prefixed environment variables; CLI flags override both. The LLM
connection config loads from models.toml beside the executable, overridable
via --models-config or ST_MODELS_CONFIG. The MCP server config loads from
mcp-servers.toml beside the executable, overridable via --mcp-config or
ST_MCP_CONFIG; the game store path loads from --store or ST_STORE_PATH.";

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{HELP}");
        return;
    }
    let cli = match cli::parse_args(&args) {
        Ok(cli) => cli,
        Err(err) => {
            eprintln!("{err}\n\n{HELP}");
            std::process::exit(2);
        }
    };

    let (settings, config_path) = Settings::load(&cli);
    match config_path {
        Some(path) if path.is_file() => println!("config file: {}", path.display()),
        Some(path) => println!("config file: {} (not found)", path.display()),
        None => println!("config file: none (executable location unknown)"),
    }

    // Store path (task 0011 T5): reported when provided via --store /
    // ST_STORE_PATH. Absent = no MCP spawning (opt-in, T6 consumes it).
    if let Some(store) = &settings.store_path {
        println!("store: {}", store.display());
    }

    // LLM connection config (game_system.md §6.7, task 0004): discovered
    // beside the executable (or via --models-config / ST_MODELS_CONFIG)
    // and validated at launch. An absent file is fine — the LLM layer is
    // opt-in until pipeline consumers land; an invalid file is fatal
    // (fail fast, exit code matches bad CLI input).
    let models_path = LlmConfig::locate(&cli, &|name| std::env::var(name));
    match LlmConfig::load(&models_path) {
        Ok(models) => println!(
            "models config: {} ({} profiles, {} roles wired)",
            models_path.display(),
            models.profiles.len(),
            models.roles.len()
        ),
        // True absence is fine; other IO failures (permissions, is-a-
        // directory) are fatal like any invalid config.
        Err(LlmConfigError::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
            println!("models config: {} (not found)", models_path.display());
        }
        Err(err) => {
            eprintln!("models config {}: {err}", models_path.display());
            std::process::exit(2);
        }
    }

    // MCP server config (task 0011 T5): discovered beside the executable
    // (or via --mcp-config / ST_MCP_CONFIG) and validated at launch. An
    // absent file is fine — MCP hosting is opt-in (absent = disabled,
    // zero behavior change) and the spawn manager (T6) consumes the
    // config; an invalid file is fatal (fail fast, exit code matches bad
    // CLI input — mirrors the models config block above).
    let mcp_path = McpServersConfig::locate(&cli, &|name| std::env::var(name));
    match McpServersConfig::load(&mcp_path) {
        Ok(mcp) => println!(
            "mcp config: {} ({} servers configured)",
            mcp_path.display(),
            mcp.servers.len()
        ),
        // True absence is fine; other IO failures (permissions, is-a-
        // directory) are fatal like any invalid config.
        Err(McpConfigError::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
            println!("mcp config: {} (not found)", mcp_path.display());
        }
        Err(err) => {
            eprintln!("mcp config {}: {err}", mcp_path.display());
            std::process::exit(2);
        }
    }

    let app = create_app(settings.clone());

    let addr = format!("{}:{}", settings.host, settings.port);
    let listener = match tokio::net::TcpListener::bind(&addr).await {
        Ok(listener) => listener,
        Err(err) => panic!("failed to bind {addr}: {err}"),
    };

    println!(
        "{} listening on http://{}",
        settings.app_name,
        listener.local_addr().expect("no local address")
    );

    axum::serve(listener, app).await.expect("server error");
}
