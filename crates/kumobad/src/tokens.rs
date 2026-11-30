use std::{
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Arc, PoisonError, RwLock},
};
use subtle::{Choice, ConstantTimeEq};

const MIN_TOKEN_BYTES: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Accepted {
    current: Vec<u8>,
    next: Option<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Files {
    current: PathBuf,
    next: Option<PathBuf>,
}

pub struct Tokens {
    files: Option<Files>,
    accepted: RwLock<Arc<Accepted>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reloaded {
    pub next: bool,
}

fn create(path: &Path) -> Result<(), String> {
    let mut random = [0u8; 32];
    std::io::Read::read_exact(
        &mut std::fs::File::open("/dev/urandom").map_err(|error| error.to_string())?,
        &mut random,
    )
    .map_err(|error| error.to_string())?;
    let token: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|error| format!("cannot create {}: {error}", path.display()))?;
    std::io::Write::write_all(&mut file, token.as_bytes()).map_err(|error| error.to_string())
}

fn token(text: &str, path: &Path) -> Result<Vec<u8>, String> {
    let token = text.trim().as_bytes().to_vec();
    if token.len() < MIN_TOKEN_BYTES {
        return Err(format!(
            "the token in {} must be at least {MIN_TOKEN_BYTES} bytes",
            path.display()
        ));
    }
    Ok(token)
}

fn read_current(path: &Path) -> Result<Vec<u8>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("cannot read token file {}: {error}", path.display()))?;
    token(&text, path)
}

fn read_next(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => token(&text, path).map(Some),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!(
            "cannot read next token file {}: {error}",
            path.display()
        )),
    }
}

fn read(files: &Files) -> Result<Accepted, String> {
    Ok(Accepted {
        current: read_current(&files.current)?,
        next: files.next.as_deref().map(read_next).transpose()?.flatten(),
    })
}

impl Tokens {
    pub fn open(
        current: PathBuf,
        create_missing: bool,
        next: Option<PathBuf>,
    ) -> Result<Self, String> {
        if create_missing && !current.exists() {
            create(&current)?;
        }
        let files = Files { current, next };
        let accepted = read(&files)?;
        Ok(Self {
            files: Some(files),
            accepted: RwLock::new(Arc::new(accepted)),
        })
    }

    #[cfg(test)]
    pub fn fixed(token: &[u8]) -> Self {
        Self {
            files: None,
            accepted: RwLock::new(Arc::new(Accepted {
                current: token.to_vec(),
                next: None,
            })),
        }
    }

    fn accepted(&self) -> Arc<Accepted> {
        self.accepted
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn readable_by_others(&self) -> Vec<(PathBuf, u32)> {
        let Some(files) = &self.files else {
            return Vec::new();
        };
        std::iter::once(&files.current)
            .chain(files.next.as_ref())
            .filter_map(|path| {
                let mode = std::fs::metadata(path).ok()?.permissions().mode() & 0o777;
                (mode & 0o077 != 0).then(|| (path.clone(), mode))
            })
            .collect()
    }

    pub fn current(&self) -> Vec<u8> {
        self.accepted().current.clone()
    }

    pub fn has_next(&self) -> bool {
        self.accepted().next.is_some()
    }

    pub fn reload(&self) -> Result<Reloaded, String> {
        let Some(files) = &self.files else {
            return Ok(Reloaded {
                next: self.has_next(),
            });
        };
        let accepted = read(files)?;
        let reloaded = Reloaded {
            next: accepted.next.is_some(),
        };
        *self
            .accepted
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Arc::new(accepted);
        Ok(reloaded)
    }

    pub fn accepts(&self, presented: &[u8]) -> bool {
        let accepted = self.accepted();
        let next = accepted
            .next
            .as_ref()
            .map_or(Choice::from(0), |next| presented.ct_eq(next));
        (presented.ct_eq(&accepted.current) | next).into()
    }
}

#[cfg(test)]
mod tests {
    use super::{Reloaded, Tokens};
    use std::{os::unix::fs::PermissionsExt, path::Path};

    fn chmod(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn names_token_files_that_others_can_read() {
        let dir = tempfile::tempdir().unwrap();
        let (current, next) = (dir.path().join("token"), dir.path().join("next"));
        write(&current, OLD);
        chmod(&current, 0o600);
        let tokens = Tokens::open(current.clone(), false, Some(next.clone())).unwrap();
        assert_eq!(tokens.readable_by_others(), Vec::new());
        write(&next, NEW);
        chmod(&next, 0o640);
        chmod(&current, 0o604);
        assert_eq!(
            tokens.readable_by_others(),
            vec![(current, 0o604), (next, 0o640)]
        );
        assert!(Tokens::fixed(b"token").readable_by_others().is_empty());
    }

    const OLD: &str = "0123456789abcdef0123456789abcdef";
    const NEW: &str = "fedcba9876543210fedcba9876543210";

    fn write(path: &Path, text: &str) {
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn creates_a_missing_default_token_and_reads_it_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("token");
        let tokens = Tokens::open(path.clone(), true, None).unwrap();
        let created = std::fs::read_to_string(&path).unwrap();
        assert_eq!(created.len(), 64);
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(tokens.accepts(created.as_bytes()));
        assert!(!tokens.has_next());
    }

    #[test]
    fn a_named_token_file_must_exist_and_be_long_enough() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("token");
        let missing = Tokens::open(path.clone(), false, None).err().unwrap();
        assert!(missing.contains(&path.display().to_string()), "{missing}");
        write(&path, "short\n");
        let short = Tokens::open(path.clone(), false, None).err().unwrap();
        assert!(short.contains("at least 32 bytes"), "{short}");
        assert!(short.contains(&path.display().to_string()), "{short}");
        write(&path, &format!("  {OLD}\n"));
        assert!(
            Tokens::open(path, false, None)
                .unwrap()
                .accepts(OLD.as_bytes())
        );
    }

    #[test]
    fn the_next_token_is_accepted_beside_the_current_one() {
        let dir = tempfile::tempdir().unwrap();
        let (current, next) = (dir.path().join("token"), dir.path().join("next"));
        write(&current, OLD);
        write(&next, NEW);
        let tokens = Tokens::open(current, false, Some(next)).unwrap();
        assert!(tokens.has_next());
        assert!(tokens.accepts(OLD.as_bytes()));
        assert!(tokens.accepts(NEW.as_bytes()));
        assert!(!tokens.accepts(b""));
        assert!(!tokens.accepts(&OLD.as_bytes()[1..]));
    }

    #[test]
    fn a_missing_next_file_means_no_next_token() {
        let dir = tempfile::tempdir().unwrap();
        let (current, next) = (dir.path().join("token"), dir.path().join("next"));
        write(&current, OLD);
        let tokens = Tokens::open(current, false, Some(next.clone())).unwrap();
        assert!(!tokens.has_next());
        assert!(!tokens.accepts(b""));
        write(&next, "short");
        let error = tokens.reload().unwrap_err();
        assert!(error.contains(&next.display().to_string()), "{error}");
    }

    #[test]
    fn a_reload_rotates_through_the_next_token_and_withdraws_it() {
        let dir = tempfile::tempdir().unwrap();
        let (current, next) = (dir.path().join("token"), dir.path().join("next"));
        write(&current, OLD);
        let tokens = Tokens::open(current.clone(), false, Some(next.clone())).unwrap();
        write(&next, NEW);
        assert_eq!(tokens.reload(), Ok(Reloaded { next: true }));
        assert!(tokens.accepts(OLD.as_bytes()) && tokens.accepts(NEW.as_bytes()));
        write(&current, NEW);
        std::fs::remove_file(&next).unwrap();
        assert_eq!(tokens.reload(), Ok(Reloaded { next: false }));
        assert!(tokens.accepts(NEW.as_bytes()));
        assert!(!tokens.accepts(OLD.as_bytes()));
    }

    #[test]
    fn a_file_that_fails_to_read_keeps_both_old_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let (current, next) = (dir.path().join("token"), dir.path().join("next"));
        write(&current, OLD);
        write(&next, NEW);
        let tokens = Tokens::open(current.clone(), true, Some(next.clone())).unwrap();
        write(&current, "truncated");
        assert!(tokens.reload().is_err());
        assert!(tokens.accepts(OLD.as_bytes()) && tokens.accepts(NEW.as_bytes()));
        std::fs::remove_file(&current).unwrap();
        let error = tokens.reload().unwrap_err();
        assert!(error.contains(&current.display().to_string()), "{error}");
        assert!(!current.exists(), "a reload created the token file");
        assert!(tokens.accepts(OLD.as_bytes()) && tokens.accepts(NEW.as_bytes()));
        write(&current, OLD);
        write(&next, "x");
        assert!(tokens.reload().is_err());
        assert!(tokens.accepts(NEW.as_bytes()));
    }
}
