use crate::stderr::Level;
use std::{
    collections::HashSet,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

pub const RESERVE_BYTES: u64 = 2 << 30;

pub struct Warmer {
    pending: Mutex<HashSet<PathBuf>>,
    queue: tokio::sync::mpsc::UnboundedSender<PathBuf>,
}

impl Warmer {
    pub fn start(runtime: kumoba::Runtime, state_dir: PathBuf, reserve: u64) -> Arc<Self> {
        let (queue, mut requests) = tokio::sync::mpsc::unbounded_channel::<PathBuf>();
        let warmer = Arc::new(Self {
            pending: Mutex::default(),
            queue,
        });
        let handle = Arc::downgrade(&warmer);
        tokio::spawn(async move {
            let mut skipped = HashSet::new();
            while let Some(image) = requests.recv().await {
                warm(&runtime, &state_dir, reserve, &image, &mut skipped).await;
                let Some(warmer) = handle.upgrade() else {
                    break;
                };
                warmer.pending().remove(&image);
            }
        });
        warmer
    }

    fn pending(&self) -> std::sync::MutexGuard<'_, HashSet<PathBuf>> {
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn request(&self, image: &Path) {
        let mut pending = self.pending();
        if pending.insert(image.to_path_buf()) && self.queue.send(image.to_path_buf()).is_err() {
            pending.remove(image);
        }
    }
}

pub fn fits(free: u64, needed: u64, reserve: u64) -> bool {
    free.checked_sub(needed).is_some_and(|left| left >= reserve)
}

fn needed(mode: kumoba::DiskMode, image: &Path, state_dir: &Path) -> std::io::Result<u64> {
    let image = std::fs::metadata(image)?;
    let clones = mode == kumoba::DiskMode::Reflink
        && std::fs::metadata(state_dir).is_ok_and(|state| state.dev() == image.dev());
    Ok(if clones { 0 } else { image.blocks() * 512 })
}

async fn warm(
    runtime: &kumoba::Runtime,
    state_dir: &Path,
    reserve: u64,
    image: &Path,
    skipped: &mut HashSet<PathBuf>,
) {
    if runtime.base_ready(image) != Some(false) {
        return;
    }
    let space = needed(runtime.disk_mode(), image, state_dir)
        .and_then(|needed| Ok((fs2::available_space(state_dir)?, needed)));
    match space {
        Ok((free, needed)) if fits(free, needed, reserve) => {
            skipped.remove(image);
            if let Err(error) = runtime.prepare_base(image).await {
                crate::stderr::event(
                    Level::Error,
                    "base_failed",
                    serde_json::json!({"image": image, "error": error.to_string()}),
                );
            }
        }
        Ok((free, needed)) => {
            if skipped.insert(image.to_path_buf()) {
                crate::stderr::event(
                    Level::Warn,
                    "base_skipped",
                    serde_json::json!({
                        "image": image,
                        "neededMib": needed >> 20,
                        "leftMib": free.saturating_sub(needed) >> 20,
                        "reserveMib": reserve >> 20,
                    }),
                );
            }
        }
        Err(error) => crate::stderr::event(
            Level::Error,
            "base_skipped",
            serde_json::json!({"image": image, "error": error.to_string()}),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warming_keeps_the_reserve_free() {
        assert!(fits(10 << 30, 4 << 30, 2 << 30));
        assert!(fits(6 << 30, 4 << 30, 2 << 30));
        assert!(!fits(6 << 30, (4 << 30) + 1, 2 << 30));
        assert!(!fits(1 << 30, 4 << 30, 0));
        assert!(fits(0, 0, 0));
    }

    #[tokio::test]
    async fn a_requested_image_gets_its_base_once_there_is_room() {
        let root = tempfile::Builder::new()
            .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .tempdir()
            .unwrap();
        let state = std::fs::canonicalize(root.path()).unwrap().join("state");
        let image = state.with_file_name("image.raw");
        std::fs::write(&image, b"disk").unwrap();
        let mut config = kumoba::RuntimeConfig::new(
            "/usr/bin/false",
            "/usr/bin/false",
            "/usr/bin/false",
            &state,
        );
        config.disk_mode = Some(kumoba::DiskMode::Layer);
        let runtime = kumoba::Runtime::open(config).await.unwrap();
        let full = Warmer::start(runtime.clone(), state.clone(), u64::MAX);
        full.request(&image);
        full.request(&image);
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert_eq!(runtime.base_ready(&image), Some(false));
        let roomy = Warmer::start(runtime.clone(), state.clone(), 0);
        roomy.request(&image);
        for _ in 0..100 {
            if runtime.base_ready(&image) == Some(true) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("the base was never prepared");
    }
}
