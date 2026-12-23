mod control;
mod hint;
mod keys;
mod pairing;
mod server;
mod session;
mod sftp;
mod tools;

use std::sync::Arc;
use std::time::Duration;
use tizenforge_app::{Application, Event};

tizenforge_app::app_main!(main);

/// The screen waits for an answer of the service.
const STEP: Duration = Duration::from_millis(250);

fn main(app: &Application) -> Result<(), Box<dyn std::error::Error>> {
    let package = app.package_id().to_string();
    let without_root = tizenforge_ssh_core::without_root(&package);
    // SAFETY: geteuid has no arguments, no side effects and always succeeds.
    if !without_root && unsafe { libc::geteuid() } != 0 {
        return Err("sshd needs the root context to listen on port 22".into());
    }
    // The app process starts with umask 0, and the shells and the SFTP server inherit it.
    // SAFETY: umask only sets the file mode mask of this process and always succeeds.
    unsafe { libc::umask(0o022) };
    let folders = app.directory_info();
    let data_dir = folders.data;
    std::fs::create_dir_all(&data_dir)?;
    let port = env_port("SSHD_PORT", if without_root { 2222 } else { 22 });
    let mut user = server::current_user();
    if without_root {
        // Smack lets no app write into the home folder of the owner.
        user.home = data_dir.join("home");
        std::fs::create_dir_all(&user.home)?;
    }
    log::info!("sshd: package={package} user={} port={port}", user.name);

    let resource = folders.resource.canonicalize()?;
    // The resource folder is <packages>/<package>/res/app.
    let root = resource.ancestors().nth(2).ok_or("the package has no folder")?;
    let packages = root.parent().ok_or("the package has no parent folder")?;
    let tools = tools::ToolPackages::new(packages, &package);
    let unsigned = tools::unsigned_launcher(root, &data_dir.join("unsigned"), without_root);

    let key = server::host_key(&data_dir).map_err(|error| format!("host key: {error}"))?;
    let config = Arc::new(server::config(key));
    let state = Arc::new(server::ServerState::new(&data_dir, user, tools, unsigned));

    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    let staging = if without_root { keys::STAGING_USER } else { keys::STAGING_ROOT };
    let mut control = control::Control::new(&data_dir, port, config, state, runtime.handle().clone(), std::path::Path::new(staging));
    while !app.stopped() {
        control.step();
        for event in app.wait(STEP)? {
            if let Event::Terminate = event {
                log::info!("sshd: terminate request");
            }
        }
    }
    runtime.shutdown_background();
    Ok(())
}

fn env_port(name: &str, default: u16) -> u16 {
    match std::env::var(name) {
        Ok(text) => match text.parse::<u16>() {
            Ok(port) if port != 0 => port,
            _ => {
                log::warn!("sshd: {name}={text} is not a port; using {default}");
                default
            }
        },
        Err(_) => default,
    }
}
