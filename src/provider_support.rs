//! Shared provider primitives. No provider URLs, account claims, entitlement,
//! Runtime or Journal ownership. Callers bind their own authority and scope.
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use jsonwebtoken::{Algorithm, DecodingKey};
use ring::rand::{SecureRandom, SystemRandom};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        io::AsRawFd,
    },
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
const MAX: usize = crate::journal::MAX_PAYLOAD;
fn error(s: &'static str) -> io::Error {
    io::Error::other(s)
}

pub(crate) fn now() -> io::Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| error("invalid system clock"))?
        .as_secs())
}
pub(crate) fn random<const N: usize>() -> io::Result<[u8; N]> {
    let mut b = [0; N];
    SystemRandom::new()
        .fill(&mut b)
        .map_err(|_| error("OS randomness unavailable"))?;
    Ok(b)
}
pub(crate) fn opaque() -> io::Result<String> {
    Ok(URL_SAFE_NO_PAD.encode(random::<32>()?))
}
fn private(meta: &fs::Metadata, dir: bool) -> bool {
    (if dir { meta.is_dir() } else { meta.is_file() })
        && meta.uid() == unsafe { libc::geteuid() }
        && meta.permissions().mode() & 0o077 == 0
}
/// Caller chooses a private directory outside the project. Reject public
/// directories and symlink files; lock serializes all profile operations.
pub(crate) struct Local<'a> {
    dir: &'a Path,
    _lock: File,
}
impl<'a> Local<'a> {
    pub(crate) fn open(dir: &'a Path, create: bool) -> io::Result<Self> {
        if create {
            match fs::DirBuilder::new().mode(0o700).create(dir) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        if !private(&fs::symlink_metadata(dir)?, true) {
            return Err(error(
                "profile directory must be private and owner-controlled",
            ));
        }
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(dir.join("lock"))?;
        if !private(&lock.metadata()?, false) {
            return Err(error("invalid profile lock"));
        }
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(error("profile is already in use"));
        }
        Ok(Self { dir, _lock: lock })
    }
    // Transfer the existing lock without retaining the profile directory.
    // The fd remains exclusively owned and closes at connection teardown.
    pub(crate) fn into_lock(self) -> File {
        self._lock
    }
    pub(crate) fn read(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(self.dir.join(name))
        {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        if !private(&file.metadata()?, false) {
            return Err(error("credential file must be owner-only"));
        }
        let mut bytes = Vec::new();
        file.take((MAX + 1) as u64).read_to_end(&mut bytes)?;
        if bytes.len() > MAX {
            return Err(error("profile file exceeds budget"));
        }
        Ok(Some(bytes))
    }
    pub(crate) fn write(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        if bytes.len() > MAX {
            return Err(error("profile file exceeds budget"));
        }
        let path = self.dir.join(format!(".tmp-{}", opaque()?));
        let result = (|| {
            let mut f = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&path)?;
            f.write_all(bytes)?;
            f.sync_all()?;
            drop(f);
            fs::rename(&path, self.dir.join(name))?;
            File::open(self.dir)?.sync_all()
        })();
        if result.is_err() {
            let _ = fs::remove_file(path);
        }
        result
    }
}

pub(crate) fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .http_status_as_error(false)
        .max_idle_connections(1)
        .timeout_global(Some(Duration::from_secs(120)))
        .build()
        .into()
}
pub(crate) fn body(mut r: ureq::http::Response<ureq::Body>) -> io::Result<Vec<u8>> {
    if r.status().as_u16() != 200 {
        return Err(error("unexpected HTTPS response status"));
    }
    let mut b = Vec::new();
    r.body_mut()
        .as_reader()
        .take((MAX + 1) as u64)
        .read_to_end(&mut b)?;
    if b.len() > MAX {
        return Err(error("HTTPS body exceeds budget"));
    }
    Ok(b)
}
// Use the JWT library's parser and claims validation unchanged. Only public
// signature verification is delegated to the ring backend already used by TLS.
enum RingVerifier {
    Rsa { n: Vec<u8>, e: Vec<u8> },
    Ec([u8; 65]),
}
impl signature::Verifier<Vec<u8>> for RingVerifier {
    fn verify(&self, message: &[u8], sig: &Vec<u8>) -> Result<(), signature::Error> {
        use ring::signature as rs;
        match self {
            Self::Rsa { n, e } => rs::RsaPublicKeyComponents {
                n: n.as_slice(),
                e: e.as_slice(),
            }
            .verify(&rs::RSA_PKCS1_2048_8192_SHA256, message, sig),
            Self::Ec(point) => {
                rs::UnparsedPublicKey::new(&rs::ECDSA_P256_SHA256_FIXED, point).verify(message, sig)
            }
        }
        .map_err(|_| signature::Error::new())
    }
}
impl jsonwebtoken::crypto::JwtVerifier for RingVerifier {
    fn algorithm(&self) -> Algorithm {
        match self {
            Self::Rsa { .. } => Algorithm::RS256,
            Self::Ec(_) => Algorithm::ES256,
        }
    }
}
fn ring_verifier(
    alg: &Algorithm,
    key: &DecodingKey,
) -> jsonwebtoken::errors::Result<Box<dyn jsonwebtoken::crypto::JwtVerifier>> {
    use jsonwebtoken::{DecodingKeyKind, errors::ErrorKind};
    if alg.family() != key.family() {
        return Err(ErrorKind::InvalidAlgorithm.into());
    }
    let verifier = match (alg, key.kind()) {
        (Algorithm::RS256, DecodingKeyKind::RsaModulusExponent { n, e }) => RingVerifier::Rsa {
            n: n.clone(),
            e: e.clone(),
        },
        (Algorithm::ES256, DecodingKeyKind::SecretOrDer(point)) => RingVerifier::Ec(
            point
                .as_slice()
                .try_into()
                .map_err(|_| ErrorKind::InvalidEcdsaKey)?,
        ),
        _ => return Err(ErrorKind::InvalidAlgorithm.into()),
    };
    Ok(Box::new(verifier))
}
pub(crate) fn jwt_backend() -> io::Result<()> {
    use jsonwebtoken::{
        crypto::{CryptoProvider, KeyUtils},
        errors::ErrorKind,
    };
    // This application consumes public JWKS; it never signs tokens, derives
    // public components from private keys, or computes JWK thumbprints.
    static PROVIDER: CryptoProvider = CryptoProvider {
        signer_factory: |_, _| Err(ErrorKind::UnsupportedAlgorithm.into()),
        verifier_factory: ring_verifier,
        key_utils: KeyUtils {
            rsa_pub_components_from_private_key: |_| Err(ErrorKind::UnsupportedAlgorithm.into()),
            rsa_pub_components_from_public_key: |_| Err(ErrorKind::UnsupportedAlgorithm.into()),
            ec_pub_components_from_private_key: |_, _| Err(ErrorKind::UnsupportedAlgorithm.into()),
            ed_pub_components_from_private_key: |_, _| Err(ErrorKind::UnsupportedAlgorithm.into()),
            compute_digest: |_, _| Err(ErrorKind::UnsupportedAlgorithm.into()),
        },
    };
    let _ = PROVIDER.install_default();
    if CryptoProvider::try_get_default().is_some_and(|p| std::ptr::eq(p, &PROVIDER)) {
        Ok(())
    } else {
        Err(error("unexpected JWT crypto provider"))
    }
}
