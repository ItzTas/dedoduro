use age::secrecy::ExposeSecret;
use dedoduro_core::archive::Group;
use dedoduro_core::ids::VersionId;
use dedoduro_core::secret::Secret;
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};
use std::fmt;
use std::io::{self, Read, Write};
use std::iter;
use thiserror::Error;
use uuid::Uuid;

const NAME_KEY_LABEL: &[u8] = b"dedoduro archive names\0";
const COMPRESSION_LEVEL: i32 = 9;
const MAX_PLAIN_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum KeyError {
    #[error("the identity file holds no identity")]
    NoIdentity,
    #[error("the identity file holds more than one identity")]
    SeveralIdentities,
    #[error("the identity is not a post-quantum age identity (AGE-SECRET-KEY-PQ-1...)")]
    Identity,
    #[error("the recovery recipient is not a post-quantum age recipient (age1pq1...)")]
    Recovery,
    #[error("the recovery recipient is the server's own recipient")]
    RecoveryIsServer,
}

#[derive(Debug, Error)]
pub enum SealError {
    #[error("cannot encrypt the archive file")]
    Encrypt(#[from] age::EncryptError),
    #[error("cannot decrypt the archive file")]
    Decrypt(#[from] age::DecryptError),
    #[error("cannot compress or read the archive file")]
    Io(#[from] io::Error),
    #[error("the archive file is too large")]
    TooLarge,
}

pub struct Keys {
    identity: age::pq::Identity,
    server: age::pq::Recipient,
    recovery: age::pq::Recipient,
    name_key: Hmac<Sha256>,
    recipients: Sha256,
}

impl fmt::Debug for Keys {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Keys(<redacted>)")
    }
}

impl Keys {
    pub fn new(identity: &Secret, recovery: &str) -> Result<Keys, KeyError> {
        let identity = identity_of(identity)?;
        let server = identity.to_public();
        let recovery: age::pq::Recipient =
            recovery.trim().parse().map_err(|_| KeyError::Recovery)?;
        if recovery == server {
            return Err(KeyError::RecoveryIsServer);
        }
        let derived = Sha256::new()
            .chain_update(NAME_KEY_LABEL)
            .chain_update(identity.to_string().expose_secret())
            .finalize();
        let name_key = Hmac::new_from_slice(&derived).map_err(|_| KeyError::Identity)?;
        let recipients = Sha256::new()
            .chain_update(Sha256::digest(server.to_string()))
            .chain_update(Sha256::digest(recovery.to_string()));
        Ok(Keys {
            identity,
            server,
            recovery,
            name_key,
            recipients,
        })
    }

    pub fn records_path(&self, group: Group) -> String {
        let project = group.project.map(Uuid::from);
        let name = self.name_of(&[
            b"records\0",
            &[u8::from(project.is_some())],
            project.as_ref().map_or(&[][..], |id| id.as_bytes()),
            group.month.to_string().as_bytes(),
        ]);
        format!("records/{name}.md.zst.age")
    }

    pub fn file_path(&self, version: VersionId) -> String {
        let name = self.name_of(&[b"files\0", Uuid::from(version).as_bytes()]);
        format!("files/{name}.zst.age")
    }

    fn name_of(&self, parts: &[&[u8]]) -> String {
        let mut mac = self.name_key.clone();
        for part in parts {
            mac.update(part);
        }
        mac.finalize()
            .into_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    pub fn content_hash(&self, plain: &[u8]) -> Vec<u8> {
        self.recipients
            .clone()
            .chain_update(plain)
            .finalize()
            .to_vec()
    }

    pub fn seal(&self, plain: &[u8]) -> Result<Vec<u8>, SealError> {
        self.seal_up_to(plain, MAX_PLAIN_BYTES)
    }

    fn seal_up_to(&self, plain: &[u8], limit: u64) -> Result<Vec<u8>, SealError> {
        if plain.len() as u64 > limit {
            return Err(SealError::TooLarge);
        }
        let recipients = [&self.server as &dyn age::Recipient, &self.recovery];
        let encryptor = age::Encryptor::with_recipients(recipients.into_iter())?;
        let encrypted = encryptor.wrap_output(Vec::new())?;
        let mut compressor = zstd::stream::write::Encoder::new(encrypted, COMPRESSION_LEVEL)?;
        compressor.write_all(plain)?;
        Ok(compressor.finish()?.finish()?)
    }

    pub fn open(&self, sealed: &[u8]) -> Result<Vec<u8>, SealError> {
        self.open_up_to(sealed, MAX_PLAIN_BYTES)
    }

    fn open_up_to(&self, sealed: &[u8], limit: u64) -> Result<Vec<u8>, SealError> {
        let identity = &self.identity as &dyn age::Identity;
        let decrypted = age::Decryptor::new_buffered(sealed)?.decrypt(iter::once(identity))?;
        let mut plain = Vec::new();
        zstd::stream::read::Decoder::new(decrypted)?
            .take(limit + 1)
            .read_to_end(&mut plain)?;
        if plain.len() as u64 > limit {
            return Err(SealError::TooLarge);
        }
        Ok(plain)
    }
}

fn identity_of(file: &Secret) -> Result<age::pq::Identity, KeyError> {
    let mut lines = file
        .expose()
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'));
    let line = lines.next().ok_or(KeyError::NoIdentity)?;
    if lines.next().is_some() {
        return Err(KeyError::SeveralIdentities);
    }
    line.parse().map_err(|_| KeyError::Identity)
}

pub fn generate() -> Secret {
    let identity = age::pq::Identity::generate();
    Secret::new(format!(
        "# public key: {}\n{}\n",
        identity.to_public(),
        identity.to_string().expose_secret()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dedoduro_core::archive::Month;
    use dedoduro_core::ids::RecordId;

    const X25519_RECIPIENT: &str = "age1ql3z7hjy54pw3hyww5ayyfg7zqgvc7w3j2elw8zmrj2kg5sfn9aqmcac8p";

    fn secret_line(identity: &age::pq::Identity) -> String {
        identity.to_string().expose_secret().to_string()
    }

    fn secret_of(identity: &age::pq::Identity) -> Secret {
        Secret::new(secret_line(identity))
    }

    fn recipient_of(identity: &age::pq::Identity) -> String {
        identity.to_public().to_string()
    }

    fn keys() -> Keys {
        let server = age::pq::Identity::generate();
        let recovery = age::pq::Identity::generate();
        Keys::new(&secret_of(&server), &recipient_of(&recovery)).unwrap()
    }

    fn group(project: Option<RecordId>, month: time::Month) -> Group {
        Group {
            project,
            month: Month { year: 2026, month },
        }
    }

    #[test]
    fn both_keys_open_a_sealed_file() {
        let server = age::pq::Identity::generate();
        let recovery = age::pq::Identity::generate();
        let keys = Keys::new(&secret_of(&server), &recipient_of(&recovery)).unwrap();
        let plain = "the diary\n".repeat(20_000).into_bytes();

        let sealed = keys.seal(&plain).unwrap();

        assert!(sealed.len() < plain.len() / 10, "{}", sealed.len());
        assert_eq!(keys.open(&sealed).unwrap(), plain);
        let reader = age::Decryptor::new(&sealed[..])
            .unwrap()
            .decrypt(iter::once(&recovery as &dyn age::Identity))
            .unwrap();
        assert_eq!(zstd::decode_all(reader).unwrap(), plain);
    }

    #[test]
    fn opening_stops_above_the_limit() {
        let keys = keys();
        let sealed = keys.seal(&[0; 1000]).unwrap();

        assert_eq!(keys.open_up_to(&sealed, 1000).unwrap().len(), 1000);
        assert!(matches!(
            keys.open_up_to(&sealed, 999),
            Err(SealError::TooLarge)
        ));
    }

    #[test]
    fn sealing_stops_above_the_limit() {
        let keys = keys();

        assert!(keys.seal_up_to(&[0; 1000], 1000).is_ok());
        assert!(matches!(
            keys.seal_up_to(&[0; 1000], 999),
            Err(SealError::TooLarge)
        ));
    }

    #[test]
    fn names_depend_on_the_identity_and_the_group() {
        let server = secret_of(&age::pq::Identity::generate());
        let recovery = recipient_of(&age::pq::Identity::generate());
        let keys_of = |identity: &Secret| Keys::new(identity, &recovery).unwrap();
        let project = Some(RecordId::new());
        let december = group(project, time::Month::December);

        let path = keys_of(&server).records_path(december);

        assert_eq!(path, keys_of(&server).records_path(december));
        let name = path
            .strip_prefix("records/")
            .and_then(|path| path.strip_suffix(".md.zst.age"))
            .unwrap();
        assert_eq!(name.len(), 64);
        assert!(name.bytes().all(|byte| byte.is_ascii_hexdigit()));
        let other_identity = secret_of(&age::pq::Identity::generate());
        for other in [
            keys_of(&server).records_path(group(project, time::Month::November)),
            keys_of(&server).records_path(group(Some(RecordId::new()), time::Month::December)),
            keys_of(&server).records_path(group(None, time::Month::December)),
            keys_of(&other_identity).records_path(december),
        ] {
            assert_ne!(path, other);
        }
    }

    #[test]
    fn file_names_depend_on_the_version() {
        let keys = keys();
        let version = VersionId::new();

        let path = keys.file_path(version);

        assert_eq!(path, keys.file_path(version));
        assert_ne!(path, keys.file_path(VersionId::new()));
        let name = path
            .strip_prefix("files/")
            .and_then(|path| path.strip_suffix(".zst.age"))
            .unwrap();
        assert_eq!(name.len(), 64);
    }

    #[test]
    fn changed_recovery_key_changes_every_hash() {
        let server = secret_of(&age::pq::Identity::generate());
        let first = recipient_of(&age::pq::Identity::generate());
        let second = recipient_of(&age::pq::Identity::generate());
        let before = Keys::new(&server, &first).unwrap();
        let after = Keys::new(&server, &second).unwrap();

        for plain in [&b""[..], b"a file"] {
            assert_eq!(before.content_hash(plain).len(), 32);
            assert_eq!(before.content_hash(plain), before.content_hash(plain));
            assert_ne!(before.content_hash(plain), after.content_hash(plain));
        }
        assert_ne!(before.content_hash(b"a"), before.content_hash(b"b"));
    }

    #[test]
    fn identity_file_with_comments_is_accepted() {
        let server = age::pq::Identity::generate();
        let recovery = recipient_of(&age::pq::Identity::generate());
        let file = format!(
            "# created today\n\n  {}  \r\n\n# end\n",
            secret_line(&server)
        );

        let keys = Keys::new(&Secret::new(file), &recovery).unwrap();
        let plain = Keys::new(&secret_of(&server), &recovery).unwrap();

        let version = VersionId::new();
        assert_eq!(keys.file_path(version), plain.file_path(version));
    }

    #[test]
    fn identity_file_without_an_identity_is_refused() {
        let recovery = recipient_of(&age::pq::Identity::generate());

        let error = Keys::new(&Secret::new("# nothing\n\n".to_string()), &recovery).err();

        assert_eq!(error, Some(KeyError::NoIdentity));
    }

    #[test]
    fn two_identities_are_refused() {
        let file = format!(
            "{}\n{}\n",
            secret_line(&age::pq::Identity::generate()),
            secret_line(&age::pq::Identity::generate())
        );
        let recovery = recipient_of(&age::pq::Identity::generate());

        let error = Keys::new(&Secret::new(file), &recovery).err();

        assert_eq!(error, Some(KeyError::SeveralIdentities));
    }

    #[test]
    fn old_x25519_keys_are_refused() {
        let server = secret_of(&age::pq::Identity::generate());
        let old = Secret::new("AGE-SECRET-KEY-1NOTAPOSTQUANTUMIDENTITY".to_string());
        let recovery = recipient_of(&age::pq::Identity::generate());

        assert_eq!(
            Keys::new(&server, X25519_RECIPIENT).err(),
            Some(KeyError::Recovery)
        );
        assert_eq!(Keys::new(&old, &recovery).err(), Some(KeyError::Identity));
    }

    #[test]
    fn recovery_key_equal_to_the_server_key_is_refused() {
        let server = age::pq::Identity::generate();

        let error = Keys::new(&secret_of(&server), &recipient_of(&server)).err();

        assert_eq!(error, Some(KeyError::RecoveryIsServer));
    }

    #[test]
    fn generated_identity_is_readable() {
        let text = generate();
        let recovery = recipient_of(&age::pq::Identity::generate());

        let lines: Vec<&str> = text.expose().split_inclusive('\n').collect();

        assert_eq!(lines.len(), 2);
        let public = lines[0].strip_prefix("# public key: ").unwrap().trim_end();
        assert!(public.starts_with("age1pq1"));
        assert!(lines[1].starts_with("AGE-SECRET-KEY-PQ-1") && lines[1].ends_with('\n'));
        assert!(Keys::new(&text, &recovery).is_ok());
        assert_eq!(
            Keys::new(&text, public).err(),
            Some(KeyError::RecoveryIsServer)
        );
    }

    #[test]
    fn key_errors_do_not_show_the_identity() {
        let secret = secret_line(&age::pq::Identity::generate());
        let recovery = recipient_of(&age::pq::Identity::generate());
        let files = [
            format!("{secret}\n{secret}\n"),
            format!("{secret}x\n"),
            format!("{secret} {secret}\n"),
        ];
        for file in files {
            let error = Keys::new(&Secret::new(file), &recovery).err().unwrap();

            let shown = format!("{error} {error:?}");
            assert!(!shown.contains(&secret[19..40]), "{}", error);
        }
        let error = Keys::new(&Secret::new(secret.clone()), &secret)
            .err()
            .unwrap();
        assert!(!format!("{error} {error:?}").contains(&secret[19..40]));
        let keys = Keys::new(&Secret::new(secret.clone()), &recovery).unwrap();
        assert_eq!(format!("{keys:?}"), "Keys(<redacted>)");
    }

    const CHUNK: usize = 64 * 1024;
    const SEALED_CHUNK: usize = CHUNK + 16;
    const NONCE: usize = 16;

    fn incompressible(length: usize) -> Vec<u8> {
        (0..length.div_ceil(32))
            .flat_map(|block| Sha256::digest(block.to_le_bytes()))
            .take(length)
            .collect()
    }

    fn payload_start(sealed: &[u8]) -> usize {
        let mac = sealed
            .windows(5)
            .position(|window| window == b"\n--- ")
            .unwrap();
        let line_end = sealed[mac + 1..]
            .iter()
            .position(|byte| *byte == b'\n')
            .unwrap();
        mac + 1 + line_end + 1 + NONCE
    }

    #[test]
    fn a_cut_sealed_file_does_not_open() {
        let keys = keys();
        let plain = incompressible(3 * CHUNK + 1000);
        let sealed = keys.seal(&plain).unwrap();
        let start = payload_start(&sealed);
        let last = start + 3 * SEALED_CHUNK;
        assert!(last < sealed.len() && sealed.len() < last + SEALED_CHUNK);

        assert_eq!(keys.open(&sealed).unwrap(), plain);
        let boundaries = (0..=3).map(|chunk| start + chunk * SEALED_CHUNK);
        let around_boundaries = boundaries.flat_map(|at| [at - 1, at, at + 1]);
        let in_header = [0, 1, 22, start / 2, start - NONCE - 1];
        let in_last_chunk = [last + 100, sealed.len() - 16, sealed.len() - 1];
        for cut in around_boundaries.chain(in_header).chain(in_last_chunk) {
            assert!(keys.open(&sealed[..cut]).is_err(), "cut at {cut}");
        }
    }

    #[test]
    fn a_changed_sealed_file_does_not_open() {
        let keys = keys();
        let sealed = keys.seal(&incompressible(3 * CHUNK)).unwrap();

        for at in [sealed.len() / 2, sealed.len() - 1] {
            let mut changed = sealed.clone();
            changed[at] ^= 1;
            assert!(keys.open(&changed).is_err(), "changed byte {at}");
        }
        assert!(keys.open(b"not an age file").is_err());
    }
}
