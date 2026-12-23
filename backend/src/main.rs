use omarchy_audio_service::launch::{self, BUILD_ID, BUILD_TARGET, default_socket_path};
use omarchy_audio_service::protocol::{self, MAX_FRAME_BYTES};
use omarchy_audio_service::server::{
    bind_socket, read_frame, serve, serve_listener, systemd_listener, write_frame,
};
use omarchy_audio_service::service::Service;
use serde_json::{Value, json};
use std::{env, error::Error, path::PathBuf, time::Duration};
use tokio::{io::BufReader, sync::watch};

#[derive(Default)]
struct Options {
    socket: Option<PathBuf>,
    stdio: bool,
    request: Option<(String, Value)>,
    plugin: bool,
    plugin_daemon: bool,
}

fn main() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap_or_else(|e| {
            eprintln!("omarchy-audio-service: {e}");
            std::process::exit(1);
        });
    let result = runtime.block_on(run());
    runtime.shutdown_timeout(Duration::from_secs(1));
    if let Err(e) = result {
        eprintln!("omarchy-audio-service: {e}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), Box<dyn Error>> {
    let opts = parse_args(env::args().skip(1))?;
    if opts.plugin {
        return Ok(launch::relay().await?);
    }
    if let Some((method, params)) = opts.request {
        let path = opts.socket.map(Ok).unwrap_or_else(default_socket_path)?;
        return request(&path, &method, params).await;
    }
    let (shutdown, receiver) = watch::channel(false);
    tokio::spawn(async move {
        let Ok(mut term) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        else {
            return;
        };
        tokio::select! { _ = tokio::signal::ctrl_c() => (), _ = term.recv() => () }
        shutdown.send_replace(true);
    });
    if opts.stdio {
        let service = Service::start()?;
        let res = serve(
            BufReader::new(tokio::io::stdin()),
            tokio::io::stdout(),
            service.clone(),
            receiver,
        )
        .await;
        service.drain().await;
        return Ok(res?);
    }
    let idle = opts.socket.is_none().then_some(Duration::from_secs(30));
    let activated = if opts.socket.is_none() && !opts.plugin_daemon {
        systemd_listener()?
    } else {
        None
    };
    let (listener, bound) = if let Some(listener) = activated {
        (listener, None)
    } else {
        let path = if opts.plugin_daemon {
            launch::socket_path()?
        } else {
            opts.socket.map(Ok).unwrap_or_else(default_socket_path)?
        };
        let mut sock = bind_socket(&path)?;
        eprintln!("listening on {}", path.display());
        (sock.take_listener(), Some(sock))
    };
    let service = Service::start()?;
    let res = serve_listener(listener, bound, service.clone(), receiver, idle).await;
    service.drain().await;
    Ok(res?)
}

async fn request(
    path: &std::path::Path,
    method: &str,
    params: Value,
) -> Result<(), Box<dyn Error>> {
    let stream = launch::connect_verified(path).await?;
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    for (id, method, params) in [("cli-hello", "hello", json!({})), ("cli-1", method, params)] {
        write_frame(
            &mut writer,
            &json!({"version": 1, "id": id, "method": method, "params": params}),
        )
        .await?;
        let frame = tokio::time::timeout(Duration::from_secs(120), read_frame(&mut reader))
            .await??
            .ok_or("Audio service closed the connection; command outcome may be unknown")?;
        let reply: Value = serde_json::from_slice(&frame)?;
        if reply["version"] != 1 || reply["id"] != id || reply.get("event").is_some() {
            return Err("Invalid service response".into());
        }
        if let Some(error) = reply.get("error") {
            return Err(serde_json::from_value::<protocol::Failure>(error.clone())?.into());
        }
        if id == "cli-1" {
            println!("{}", serde_json::to_string(&reply["result"])?);
        }
    }
    Ok(())
}

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Options, Box<dyn Error>> {
    let mut opts = Options::default();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--plugin" if !opts.plugin => opts.plugin = true,
            "--plugin-daemon" if !opts.plugin_daemon => opts.plugin_daemon = true,
            "--build-info" => {
                println!(
                    "{}",
                    json!({"buildId": BUILD_ID, "target": BUILD_TARGET, "version": env!("CARGO_PKG_VERSION"), "protocolVersion": 1})
                );
                std::process::exit(0);
            }
            "--socket" if opts.socket.is_none() => {
                let path = PathBuf::from(args.next().ok_or("--socket requires a path")?);
                if !path.is_absolute() {
                    return Err("--socket requires an absolute path".into());
                }
                opts.socket = Some(path);
            }
            "--stdio" if !opts.stdio => opts.stdio = true,
            "--request" if opts.request.is_none() => {
                let method = args
                    .next()
                    .ok_or("--request requires a method and JSON parameters")?;
                let raw = args.next().ok_or("--request requires JSON parameters")?;
                if raw.len() > MAX_FRAME_BYTES {
                    return Err("Command is too large".into());
                }
                opts.request = Some((method, serde_json::from_str(&raw)?));
            }
            "--version" => {
                println!("{}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            "--help" | "-h" => {
                println!(
                    "Usage: omarchy-audio-service [--plugin | --socket PATH | --stdio]\n       omarchy-audio-service [--socket PATH] --request METHOD PARAMS_JSON\n       omarchy-audio-service --build-info"
                );
                std::process::exit(0);
            }
            _ => return Err(format!("Unknown or repeated option: {arg}").into()),
        }
    }
    if (opts.plugin || opts.plugin_daemon)
        && (opts.socket.is_some()
            || opts.request.is_some()
            || opts.stdio
            || (opts.plugin && opts.plugin_daemon))
    {
        return Err("Plugin modes cannot be combined with other modes".into());
    }
    if opts.stdio && (opts.socket.is_some() || opts.request.is_some()) {
        return Err("--stdio cannot be combined with --socket or --request".into());
    }
    Ok(opts)
}
