//! The owner check of a root request as proof the deciding process verifies itself.
//!
//! "The check passed", said by a program in the user's session, proves nothing: any other
//! program in the same unlocked session could say it too. So where the owner check is shown
//! by the platform's key store rather than asked of a system authority directly, the decision
//! rests on proof the deciding process checks on its own:
//! - a signature, by the account's own key, of a fresh challenge made for this one request.
//!   The key's private part never leaves the platform's key store (Windows Hello, the Secure
//!   Enclave), which signs only after its own check of the person. A signature that verifies
//!   with the account's registered public key therefore says its owner passed that check now;
//! - or the account's credentials, which the deciding process checks itself with the OS and
//!   wipes from memory at once. Nothing is stored or logged.
//!
//! The rules live here, once, for every platform: what a challenge says and what it is bound to
//! (the account, the app, the request, its purpose, the time), that each challenge is used once
//! and only until its request's time runs out, which answers count, and when a key is
//! registered or replaced. The platform supplies only the key operations, through
//! [`OwnerKeys`]: verifying a signature with a public key, and checking credentials.
//!
//! A key is registered at the account's first owner check, made through the platform's own
//! check of the person ([`KeyStep::Create`]). When a signature no longer verifies (the key was
//! removed, or Windows Hello was set up again), the account's credentials are checked first,
//! and only then is a new key registered in its place ([`KeyStep::Replace`]). A new key is never
//! taken on a signature alone while the account has one.

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Instant, SystemTime};

use crate::root_approval::{ApprovalRequest, PromptAnswer};
use crate::settings::SettingsStore;

/// The first line of every challenge, which says what the signed text is, so a signature made
/// for anything else can never pass for an owner check.
pub const CHALLENGE_LABEL: &str = "Desktop Subsystem for Android root owner check, version 1";

/// The most a field of a proof may hold, so a client cannot make the service hold more.
const FIELD_LIMIT: usize = 64 * 1024;

/// What the platform is asked to do with the account's key for one owner check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyStep {
    /// The account has a registered key: sign the challenge with it.
    Sign,
    /// The account has no key yet: make one through the platform's own check of the person,
    /// and sign the challenge with it.
    Create,
    /// The account's key no longer verified: check the account's credentials, then make a new
    /// key and sign the challenge with it.
    Replace,
}

impl KeyStep {
    fn code(self) -> u8 {
        match self {
            KeyStep::Sign => 1,
            KeyStep::Create => 2,
            KeyStep::Replace => 3,
        }
    }

    fn from_code(code: u8) -> Option<KeyStep> {
        match code {
            1 => Some(KeyStep::Sign),
            2 => Some(KeyStep::Create),
            3 => Some(KeyStep::Replace),
            _ => None,
        }
    }
}

/// One owner check's challenge: what to do with the key, and the text to sign.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnerChallenge {
    pub step: KeyStep,
    /// The text the account's key signs: [`CHALLENGE_LABEL`], then the account, the app, the
    /// request, its purpose, the time it was made and a fresh random nonce, one per line.
    pub message: Vec<u8>,
}

impl OwnerChallenge {
    /// The challenge as one frame, for a platform that hands it to another process.
    pub fn encode(&self) -> Vec<u8> {
        let mut frame = vec![self.step.code()];
        frame.extend_from_slice(&self.message);
        frame
    }

    /// The challenge a frame made by [`Self::encode`] holds.
    pub fn decode(frame: &[u8]) -> Option<OwnerChallenge> {
        let (&code, message) = frame.split_first()?;
        if message.is_empty() || message.len() > FIELD_LIMIT {
            return None;
        }
        Some(OwnerChallenge {
            step: KeyStep::from_code(code)?,
            message: message.to_vec(),
        })
    }
}

/// Overwrites `bytes` with zeros in a way the compiler keeps, for memory that held a password.
pub fn wipe(bytes: &mut [u8]) {
    for byte in bytes.iter_mut() {
        // A volatile write, so the wipe is not optimised away.
        // SAFETY: a valid, aligned pointer to a byte of the slice.
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
}

/// A password as typed, UTF-8, wiped from memory when dropped. It is never cloned, printed or
/// stored.
pub struct Password(Vec<u8>);

impl Password {
    pub fn new(bytes: Vec<u8>) -> Password {
        Password(bytes)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl Drop for Password {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}

impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Password(..)")
    }
}

impl PartialEq for Password {
    fn eq(&self, other: &Password) -> bool {
        self.0 == other.0
    }
}

impl Eq for Password {}

/// An account's credentials as the person typed them into the platform's own credential
/// prompt: the account's name as typed (`DOMAIN\name`, `name@domain` or `name`), the domain
/// when the prompt gave it apart, and the password.
#[derive(Debug, PartialEq, Eq)]
pub struct Credentials {
    pub user: String,
    pub domain: String,
    pub password: Password,
}

/// What the owner check's platform part answered.
#[derive(Debug, PartialEq, Eq)]
pub enum OwnerProof {
    /// Only that the check passed. It is proof only where the deciding process asked the
    /// system's own authority itself (polkit on Linux), never where the answer came from
    /// another program.
    Passed,
    /// The account's key signed `challenge`.
    Signed {
        challenge: Vec<u8>,
        signature: Vec<u8>,
    },
    /// A key made in this check, its public key, and its signature of `challenge`. A key that
    /// replaces another comes with the account's credentials, checked first.
    NewKey {
        challenge: Vec<u8>,
        public_key: Vec<u8>,
        signature: Vec<u8>,
        credentials: Option<Credentials>,
    },
    /// The account's own credentials, for an account the platform's key store cannot serve
    /// (Windows Hello not set up), in answer to `challenge`.
    Credentials {
        challenge: Vec<u8>,
        credentials: Credentials,
    },
    /// The platform's key store no longer has the account's key.
    KeyMissing { challenge: Vec<u8> },
    /// The check did not pass, or could not be shown: refused, dismissed, timed out or
    /// unavailable, as for the administrator prompt.
    Failed(PromptAnswer),
}

const SIGNED: u8 = 1;
const NEW_KEY: u8 = 2;
const NEW_KEY_WITH_CREDENTIALS: u8 = 3;
const CREDENTIALS: u8 = 4;
const KEY_MISSING: u8 = 5;

impl OwnerProof {
    /// The proof as one frame, for a platform whose owner check runs in another process. Only
    /// proofs travel this way; a check that did not pass says so by how its process ends.
    pub fn encode(&self) -> Option<Vec<u8>> {
        let mut frame = Vec::new();
        let field = |frame: &mut Vec<u8>, bytes: &[u8]| {
            frame.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            frame.extend_from_slice(bytes);
        };
        let credentials = |frame: &mut Vec<u8>, credentials: &Credentials| {
            field(frame, credentials.user.as_bytes());
            field(frame, credentials.domain.as_bytes());
            field(frame, credentials.password.as_bytes());
        };
        match self {
            OwnerProof::Signed {
                challenge,
                signature,
            } => {
                frame.push(SIGNED);
                field(&mut frame, challenge);
                field(&mut frame, signature);
            }
            OwnerProof::NewKey {
                challenge,
                public_key,
                signature,
                credentials: given,
            } => {
                frame.push(if given.is_some() {
                    NEW_KEY_WITH_CREDENTIALS
                } else {
                    NEW_KEY
                });
                field(&mut frame, challenge);
                field(&mut frame, public_key);
                field(&mut frame, signature);
                if let Some(given) = given {
                    credentials(&mut frame, given);
                }
            }
            OwnerProof::Credentials {
                challenge,
                credentials: given,
            } => {
                frame.push(CREDENTIALS);
                field(&mut frame, challenge);
                credentials(&mut frame, given);
            }
            OwnerProof::KeyMissing { challenge } => {
                frame.push(KEY_MISSING);
                field(&mut frame, challenge);
            }
            OwnerProof::Passed | OwnerProof::Failed(_) => return None,
        }
        Some(frame)
    }

    /// The proof a frame made by [`Self::encode`] holds; `None` for anything else. The caller
    /// wipes the frame afterwards, as it may hold a password.
    pub fn decode(frame: &[u8]) -> Option<OwnerProof> {
        let (&tag, mut rest) = frame.split_first()?;
        let mut field = || -> Option<Vec<u8>> {
            if rest.len() < 4 {
                return None;
            }
            let (len, tail) = rest.split_at(4);
            let len = u32::from_le_bytes(len.try_into().ok()?) as usize;
            if len > FIELD_LIMIT || len > tail.len() {
                return None;
            }
            let (bytes, tail) = tail.split_at(len);
            rest = tail;
            Some(bytes.to_vec())
        };
        let text = |bytes: Vec<u8>| String::from_utf8(bytes).ok();
        let proof = match tag {
            SIGNED => OwnerProof::Signed {
                challenge: field()?,
                signature: field()?,
            },
            NEW_KEY | NEW_KEY_WITH_CREDENTIALS => {
                let (challenge, public_key, signature) = (field()?, field()?, field()?);
                let credentials = if tag == NEW_KEY_WITH_CREDENTIALS {
                    Some(Credentials {
                        user: text(field()?)?,
                        domain: text(field()?)?,
                        password: Password::new(field()?),
                    })
                } else {
                    None
                };
                OwnerProof::NewKey {
                    challenge,
                    public_key,
                    signature,
                    credentials,
                }
            }
            CREDENTIALS => OwnerProof::Credentials {
                challenge: field()?,
                credentials: Credentials {
                    user: text(field()?)?,
                    domain: text(field()?)?,
                    password: Password::new(field()?),
                },
            },
            KEY_MISSING => OwnerProof::KeyMissing {
                challenge: field()?,
            },
            _ => return None,
        };
        rest.is_empty().then_some(proof)
    }
}

/// What checking an account's credentials found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialCheck {
    /// They are the account's own, and right.
    Passed,
    /// They are wrong, or another account's.
    Refused,
    /// The OS could not check them; the detail says why.
    Unavailable(String),
}

/// The key operations the platform supplies to the owner check. Nothing here decides: the
/// rules are [`OwnerProofs`]'.
pub trait OwnerKeys: Send + Sync {
    /// Whether `signature` is `public_key`'s signature of `message`, in the platform's key
    /// format (an RSA key as X.509 SubjectPublicKeyInfo for Windows Hello, an uncompressed
    /// P-256 point for the Secure Enclave). A key or signature it cannot read does not verify.
    fn verify(&self, public_key: &[u8], message: &[u8], signature: &[u8]) -> bool;

    /// Checks `credentials` with the OS, and whether they are the account `account`'s own.
    /// The password is wiped when `credentials` is dropped, right after.
    fn check_credentials(&self, account: &str, credentials: &Credentials) -> CredentialCheck {
        let _ = (account, credentials);
        CredentialCheck::Unavailable("this computer checks no credentials itself".to_string())
    }
}

/// What a proof came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The owner passed; the words say how, for the log.
    Passed(String),
    /// The signature did not verify with the registered key: the account's credentials have to
    /// be checked, and a new key made, in a [`KeyStep::Replace`] round.
    Replace,
    /// The answer is not proof; the words say why, for the log.
    Refused(String),
    /// The check did not pass or could not be shown.
    Failed(PromptAnswer),
}

/// A challenge made and not yet answered.
struct Issued {
    account: String,
    step: KeyStep,
    message: Vec<u8>,
    /// When its request runs out of time; an answer after it does not count.
    expires: Instant,
}

/// The owner check's rules for one service: makes each challenge, takes each answer once, and
/// registers and replaces the accounts' keys in the settings, where each account's other root
/// approval state is kept.
pub struct OwnerProofs {
    keys: Arc<dyn OwnerKeys>,
    store: Arc<dyn SettingsStore>,
    /// Challenges made and not answered yet. Each is removed when its round ends, whatever the
    /// answer, and one whose request ran out of time the next time a challenge is made.
    open: Mutex<Vec<Issued>>,
}

impl OwnerProofs {
    /// The rules, with the platform's key operations `keys` and the accounts' keys kept in
    /// `store`.
    pub fn new(keys: Arc<dyn OwnerKeys>, store: Arc<dyn SettingsStore>) -> OwnerProofs {
        OwnerProofs {
            keys,
            store,
            open: Mutex::new(Vec::new()),
        }
    }

    fn open(&self) -> MutexGuard<'_, Vec<Issued>> {
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        open.retain(|issued| issued.expires > now);
        open
    }

    /// The step the account's next check starts with: sign with its key, or make its first.
    pub fn first_step(&self, account: &str) -> Result<KeyStep, String> {
        Ok(match self.store.root_owner_key(account)? {
            Some(_) => KeyStep::Sign,
            None => KeyStep::Create,
        })
    }

    /// A fresh challenge for `account`'s owner check of `request`, good until `expires`, when
    /// the request's time runs out.
    pub fn issue(
        &self,
        account: &str,
        request: &ApprovalRequest,
        step: KeyStep,
        expires: Instant,
    ) -> Result<OwnerChallenge, String> {
        let nonce = dsa_protocol::auth::nonce()?;
        let issued_ms = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        // One part per line, and every part that comes from outside cut to one line, so no
        // part can pass for another.
        let line = |text: &str| text.replace(['\r', '\n'], " ");
        let message = format!(
            "{CHALLENGE_LABEL}\naccount {}\napp {}\nrequest {}\npurpose {:?}\nissued {issued_ms}\n\
             nonce {}\n",
            line(account),
            line(request.package()),
            request.request_id,
            request.purpose,
            crate::hex::encode(&nonce),
        )
        .into_bytes();
        self.open().push(Issued {
            account: account.to_string(),
            step,
            message: message.clone(),
            expires,
        });
        Ok(OwnerChallenge { step, message })
    }

    /// Takes `challenge`, made for `account`, once: `None` when it was not made here, was made
    /// for another account, was answered already, or its time ran out.
    fn take(&self, account: &str, challenge: &[u8]) -> Option<Issued> {
        let mut open = self.open();
        let at = open
            .iter()
            .position(|issued| issued.account == account && issued.message == challenge)?;
        Some(open.swap_remove(at))
    }

    /// What `proof`, `account`'s answer to `asked`, the challenge this service made for this
    /// round of the request, comes to. `asked` is used up whatever the answer, so no challenge
    /// stays open past its round. A key it registers or replaces is stored before it says so.
    pub fn verify(&self, account: &str, asked: &OwnerChallenge, proof: OwnerProof) -> Verdict {
        let issued = self.take(account, &asked.message);
        let challenge = match &proof {
            OwnerProof::Failed(answer) => return Verdict::Failed(answer.clone()),
            OwnerProof::Passed => {
                return Verdict::Refused(
                    "the owner check said only that it passed, which is no proof this service \
                     can verify"
                        .to_string(),
                )
            }
            OwnerProof::Signed { challenge, .. }
            | OwnerProof::NewKey { challenge, .. }
            | OwnerProof::Credentials { challenge, .. }
            | OwnerProof::KeyMissing { challenge } => challenge.clone(),
        };
        let issued = match issued {
            Some(issued) if issued.message == challenge => issued,
            _ => {
                return Verdict::Refused(
                    "the owner check answered another challenge than the one made for this \
                     request, or one already used or out of time"
                        .to_string(),
                )
            }
        };
        let stored = match self.store.root_owner_key(account) {
            Ok(stored) => stored,
            Err(why) => {
                return Verdict::Failed(PromptAnswer::Unavailable(format!(
                    "the account's owner check key cannot be read: {why}"
                )))
            }
        };
        match proof {
            OwnerProof::Signed { signature, .. } => match stored {
                Some(key) if self.keys.verify(&key, &issued.message, &signature) => {
                    Verdict::Passed("a signature by the account's key".to_string())
                }
                // Removed, or the platform's check set up again: the credentials decide.
                Some(_) if issued.step == KeyStep::Sign => Verdict::Replace,
                _ => Verdict::Refused(
                    "the owner check's signature does not verify with the account's key"
                        .to_string(),
                ),
            },
            OwnerProof::KeyMissing { .. } if issued.step == KeyStep::Sign && stored.is_some() => {
                Verdict::Replace
            }
            OwnerProof::KeyMissing { .. } => {
                Verdict::Refused("the owner check has no key, and none was asked of it".to_string())
            }
            OwnerProof::NewKey {
                public_key,
                signature,
                credentials,
                ..
            } => {
                let first = issued.step == KeyStep::Create && stored.is_none();
                let replacing = issued.step == KeyStep::Replace;
                match (first, replacing, &credentials) {
                    (true, _, _) => {}
                    (_, true, Some(given)) => match self.keys.check_credentials(account, given) {
                        CredentialCheck::Passed => {}
                        CredentialCheck::Refused => {
                            return Verdict::Failed(PromptAnswer::Denied);
                        }
                        CredentialCheck::Unavailable(why) => {
                            return Verdict::Failed(PromptAnswer::Unavailable(why));
                        }
                    },
                    _ => {
                        return Verdict::Refused(
                            "the owner check offered a new key while the account has one, \
                             without the account's credentials"
                                .to_string(),
                        )
                    }
                }
                drop(credentials);
                if public_key.is_empty()
                    || !self.keys.verify(&public_key, &issued.message, &signature)
                {
                    return Verdict::Refused(
                        "the new key's signature of the challenge does not verify".to_string(),
                    );
                }
                if let Err(why) = self.store.set_root_owner_key(account, Some(&public_key)) {
                    return Verdict::Failed(PromptAnswer::Unavailable(format!(
                        "the account's new owner check key cannot be kept: {why}"
                    )));
                }
                Verdict::Passed(if replacing {
                    "the account's credentials, then a signature by its new key, which replaces \
                     the old one"
                        .to_string()
                } else {
                    "a signature by the account's first key, now registered".to_string()
                })
            }
            OwnerProof::Credentials { credentials, .. } => {
                match self.keys.check_credentials(account, &credentials) {
                    CredentialCheck::Passed => {
                        Verdict::Passed("the account's own credentials".to_string())
                    }
                    CredentialCheck::Refused => Verdict::Failed(PromptAnswer::Denied),
                    CredentialCheck::Unavailable(why) => {
                        Verdict::Failed(PromptAnswer::Unavailable(why))
                    }
                }
            }
            // Both were answered before the challenge was looked up.
            OwnerProof::Passed | OwnerProof::Failed(_) => {
                Verdict::Refused("the owner check gave no proof".to_string())
            }
        }
    }
}
