//! `task-man-helper`: started by D-Bus activation (as root) the first time the app
//! needs it, and exits after 30 seconds without requests.
use std::{sync::Arc, time::{Duration, Instant}};
use tm_core::elevated::{BUS_NAME, OBJECT_PATH};
use tm_helper::{Helper, Polkit};

const IDLE_EXIT: Duration = Duration::from_secs(30);

fn main() -> zbus::Result<()> {
    zbus::block_on(async {
        let helper = Helper::new(Arc::new(Polkit));
        let last = helper.last_activity.clone();
        let _conn = zbus::connection::Builder::system()?
            .name(BUS_NAME)?
            .serve_at(OBJECT_PATH, helper)?
            .build()
            .await?;
        // A root daemon shouldn't linger: leave when nobody has used it for a while.
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(5));
            if Instant::now().duration_since(*last.lock().unwrap()) > IDLE_EXIT { std::process::exit(0); }
        });
        std::future::pending::<()>().await;
        Ok(())
    })
}
