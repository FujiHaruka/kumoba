use crate::stderr::Level;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

pub const SPARE_BYTES: u64 = 2 << 30;

pub struct Warmer {
    pending: Mutex<HashSet<PathBuf>>,
    queue: tokio::sync::mpsc::UnboundedSender<PathBuf>,
}

impl Warmer {
    pub fn start(runtime: kumoba::Runtime, spare: u64) -> Arc<Self> {
        let (queue, mut requests) = tokio::sync::mpsc::unbounded_channel::<PathBuf>();
        let warmer = Arc::new(Self {
            pending: Mutex::default(),
            queue,
        });
        let handle = Arc::downgrade(&warmer);
        tokio::spawn(async move {
            let mut skipped = HashSet::new();
            while let Some(image) = requests.recv().await {
                warm(&runtime, spare, &image, &mut skipped).await;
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

async fn warm(runtime: &kumoba::Runtime, spare: u64, image: &Path, skipped: &mut HashSet<PathBuf>) {
    if runtime.base_ready(image) != Some(false) {
        return;
    }
    match runtime.prepare_base(image, spare).await {
        Ok(()) => {
            skipped.remove(image);
        }
        Err(kumoba::Error::DiskFull {
            needed_bytes,
            free_bytes,
            min_free_bytes,
        }) => {
            if skipped.insert(image.to_path_buf()) {
                crate::stderr::event(
                    Level::Warn,
                    "base_skipped",
                    serde_json::json!({
                        "image": image,
                        "neededMib": needed_bytes >> 20,
                        "freeMib": free_bytes >> 20,
                        "minFreeMib": min_free_bytes >> 20,
                    }),
                );
            }
        }
        Err(error) => crate::stderr::event(
            Level::Error,
            "base_failed",
            serde_json::json!({"image": image, "error": error.to_string()}),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_requested_image_gets_its_base_once_there_is_room() {
        let root = tempfile::Builder::new()
            .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .tempdir()
            .unwrap();
        let root = std::fs::canonicalize(root.path()).unwrap();
        let image = root.join("image.raw");
        std::fs::write(&image, b"disk").unwrap();
        let runtime = |state: &str, min_free_disk_bytes: u64| {
            let mut config = kumoba::RuntimeConfig::new(
                "/usr/bin/false",
                "/usr/bin/false",
                "/usr/bin/false",
                root.join(state),
            );
            config.disk_mode = Some(kumoba::DiskMode::Layer);
            config.min_free_disk_bytes = min_free_disk_bytes;
            kumoba::Runtime::open(config)
        };
        let full = runtime("full", 0).await.unwrap();
        let warmer = Warmer::start(full.clone(), u64::MAX >> 1);
        warmer.request(&image);
        warmer.request(&image);
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert_eq!(full.base_ready(&image), Some(false));
        assert_eq!(
            crate::stderr::recorded::matching(
                |line| line["event"] == "base_skipped" && line["image"] == image.to_str().unwrap()
            )
            .len(),
            1
        );
        let roomy = runtime("roomy", 0).await.unwrap();
        Warmer::start(roomy.clone(), 0).request(&image);
        for _ in 0..100 {
            if roomy.base_ready(&image) == Some(true) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("the base was never prepared");
    }
}
