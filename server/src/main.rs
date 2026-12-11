//! Binary entry point: serve the app. Settings layer, lowest precedence
//! first: built-in defaults, config file beside the executable
//! (`serious-tavern.env`), `ST_`-prefixed environment variables, CLI flags.

use serious_tavern::cli;
use serious_tavern::config::Settings;
use serious_tavern::create_app;

const HELP: &str = "\
serious-tavern

Options:
  --app-name <name>  Application name
  --debug            Enable debug mode
  --host <addr>      Bind address (default 127.0.0.1)
  --port <port>      Bind port (default 8000)
  -h, --help         Show this help

Settings also load from serious-tavern.env beside the executable and from
ST_-prefixed environment variables; CLI flags override both.";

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
