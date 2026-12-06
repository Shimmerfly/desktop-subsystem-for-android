//! The passkey ceremonies of the user's Android, performed with the Mac's passkeys.
//!
//! The service checks each request first (the app's signature against the relying party's
//! Digital Asset Links); only a checked one reaches this follower, which watches the
//! ceremonies over the local API ([`serve`]) and hands each to the [`Perform`] function (on a
//! Mac, AuthenticationServices: `crate::devices::passkeys`). What became of it goes back over
//! another connection. A ceremony Android withdraws is canceled. Nothing about a ceremony ends
//! the follower, and the follower reconnects when the service restarts.
//!
//! What macOS can sign: its passkeys sign the hash of client data that macOS writes itself,
//! from the challenge and the origin it is given (a browser's request, which needs the
//! `com.apple.developer.web-browser.public-key-credential` entitlement). macOS takes no hash
//! made elsewhere. So a ceremony is performed only when the client data Android is answered
//! with is exactly what macOS writes ([`mac_client_data`]), and the result is checked again
//! ([`result_of`]): a signature over other client data would fail at the relying party, and
//! is never handed back as a success.

use std::sync::mpsc::RecvTimeoutError;
use std::sync::Arc;
use std::time::Duration;

use dsa_host_core::passkeys::encoding::from_base64url;
use dsa_host_core::passkeys::follower::{follow_passkeys, Cancel, PasskeyFollowing, PasskeyRun};
use dsa_host_core::passkeys::{Ceremony, CeremonyResult};
use dsa_transport::Connector;
use serde_json::Value;

use super::Log;

/// How the follower talks to the service.
const FOLLOWING: PasskeyFollowing = PasskeyFollowing {
    build: "dsa-devices passkeys",
    answer: Duration::from_secs(5),
    thread_name: "dsa-passkey",
};

/// The error domain of AuthenticationServices' authorization errors.
pub const AUTHORIZATION_ERROR_DOMAIN: &str = "com.apple.AuthenticationServices.AuthorizationError";

/// The COSE algorithm the Mac's passkeys sign with: ES256.
pub const ES256: i32 = -7;

/// Why a ceremony whose client data macOS cannot write is not performed.
pub const OWN_CLIENT_DATA: &str = "macOS signs only client data it writes itself, and this \
     ceremony's client data is not written the way macOS writes it, so the relying party would \
     refuse the passkey";

/// Performs one ceremony (number `id`) and says what became of it. It may block until the
/// person answers; it ends early, canceled, once the request is withdrawn.
pub type Perform = Arc<dyn Fn(u64, Ceremony, &Cancel) -> CeremonyResult + Send + Sync>;

/// What the Mac's authenticator gave back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MacOutcome {
    Registered {
        credential_id: Vec<u8>,
        attestation_object: Vec<u8>,
        client_data_json: Vec<u8>,
    },
    Asserted {
        credential_id: Vec<u8>,
        authenticator_data: Vec<u8>,
        signature: Vec<u8>,
        user_handle: Vec<u8>,
        client_data_json: Vec<u8>,
    },
    /// The ceremony failed: the error's domain, code and text.
    Error {
        domain: String,
        code: i64,
        message: String,
    },
}

/// What macOS is given to write the client data from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacClientData {
    pub challenge: Vec<u8>,
    pub origin: String,
}

/// The client data WebAuthn's serialization makes of these, as a browser engine writes it:
/// `type`, `challenge`, `origin`, `crossOrigin`, in that order, with nothing between.
/// The service writes the ceremony's client data the same way, so the two agree.
pub fn webauthn_client_data(kind: &str, challenge: &[u8], origin: &str) -> String {
    dsa_host_core::passkeys::client_data_json(kind, challenge, origin)
}

/// What macOS is to be given for `ceremony`, or why the Mac cannot perform it: a browser's own
/// client data hash, client data macOS would not write the same, or algorithms it has none
/// of.
pub fn mac_client_data(ceremony: &Ceremony) -> Result<MacClientData, CeremonyResult> {
    if ceremony.client_data_json.is_empty() {
        return Err(CeremonyResult::Unavailable(
            "the browser gave only its own client data hash, and macOS signs only client data \
             it writes itself"
                .into(),
        ));
    }
    if ceremony.create && !ceremony.algorithms.is_empty() && !ceremony.algorithms.contains(&ES256) {
        return Err(CeremonyResult::NotAllowed(
            "the relying party takes none of the algorithms this Mac's passkeys sign with \
             (ES256)"
                .into(),
        ));
    }
    let parsed: Value = serde_json::from_slice(&ceremony.client_data_json)
        .map_err(|_| CeremonyResult::Failed("the client data is not JSON".into()))?;
    let field = |name: &str| parsed.get(name).and_then(Value::as_str).unwrap_or_default();
    let kind = if ceremony.create {
        "webauthn.create"
    } else {
        "webauthn.get"
    };
    let challenge = from_base64url(field("challenge"))
        .filter(|challenge| !challenge.is_empty())
        .ok_or_else(|| CeremonyResult::Failed("the client data has no challenge".into()))?;
    let origin = field("origin").to_string();
    if field("type") != kind || origin.is_empty() {
        return Err(CeremonyResult::Failed(
            "the client data is not for this ceremony".into(),
        ));
    }
    if webauthn_client_data(kind, &challenge, &origin).as_bytes()
        != ceremony.client_data_json.as_slice()
    {
        return Err(CeremonyResult::Unavailable(OWN_CLIENT_DATA.into()));
    }
    Ok(MacClientData { challenge, origin })
}

/// What a failed ceremony means to the app.
pub fn error_result(domain: &str, code: i64, message: &str) -> CeremonyResult {
    let lower = message.to_ascii_lowercase();
    let not_entitled = [
        "entitle",
        "application identifier",
        "not associated",
        "not authorized",
    ]
    .iter()
    .any(|word| lower.contains(word));
    let said = if message.is_empty() {
        format!("{domain} {code}")
    } else {
        format!("{message} ({domain} {code})")
    };
    if domain != AUTHORIZATION_ERROR_DOMAIN {
        return CeremonyResult::Failed(said);
    }
    match code {
        // ASAuthorizationErrorCanceled.
        1001 => CeremonyResult::Canceled(said),
        _ if not_entitled => CeremonyResult::Unavailable(format!(
            "this copy of DSA is not allowed to use the Mac's passkeys for other apps: {said}"
        )),
        // Unknown, InvalidResponse, NotHandled, Failed, NotInteractive and
        // MatchedExcludedCredential: WebAuthn's NotAllowedError (InvalidStateError for an
        // excluded credential, which apps treat alike), which tells the relying party nothing
        // more than that it did not happen.
        _ => CeremonyResult::NotAllowed(said),
    }
}

/// What became of `ceremony`, from what the Mac gave back. A result over client data other
/// than the ceremony's is a failure, never a success.
pub fn result_of(ceremony: &Ceremony, outcome: MacOutcome) -> CeremonyResult {
    let mismatch = |signed: &[u8]| {
        (signed != ceremony.client_data_json.as_slice()).then(|| {
            CeremonyResult::Failed(
                "macOS signed client data other than the ceremony's, so the result was not \
                 used"
                    .into(),
            )
        })
    };
    match outcome {
        MacOutcome::Registered {
            credential_id,
            attestation_object,
            client_data_json,
        } => {
            if !ceremony.create {
                return CeremonyResult::Failed("macOS made a passkey when asked to use one".into());
            }
            if let Some(failed) = mismatch(&client_data_json) {
                return failed;
            }
            if attestation_object.is_empty() {
                return CeremonyResult::Failed("macOS gave the passkey no attestation".into());
            }
            CeremonyResult::Created {
                credential_id,
                attestation_object,
                transports: vec!["internal".into(), "hybrid".into()],
            }
        }
        MacOutcome::Asserted {
            credential_id,
            authenticator_data,
            signature,
            user_handle,
            client_data_json,
        } => {
            if ceremony.create {
                return CeremonyResult::Failed(
                    "macOS used a passkey when asked to make one".into(),
                );
            }
            if let Some(failed) = mismatch(&client_data_json) {
                return failed;
            }
            CeremonyResult::Asserted {
                credential_id,
                authenticator_data,
                signature,
                user_handle,
            }
        }
        MacOutcome::Error {
            domain,
            code,
            message,
        } => error_result(&domain, code, &message),
    }
}

/// How long a canceled prompt may take to say it ended.
pub const CANCEL_WAIT: Duration = Duration::from_secs(5);

/// Waits for the outcome of `ceremony`'s prompt, which `next` gives (waiting at most the time
/// it is handed), and says what became of it. A withdrawal cancels the prompt through `cancel`
/// from the thread that withdraws it, so the wait ends with the prompt and nothing looks at
/// the request on a timer. When the relying party's time runs out, the prompt is canceled here
/// and given [`CANCEL_WAIT`] to say it ended.
pub fn await_prompt(
    ceremony: &Ceremony,
    withdrawal: &Cancel,
    cancel: impl Fn() + Clone + Send + 'static,
    mut next: impl FnMut(Duration) -> Result<MacOutcome, RecvTimeoutError>,
) -> CeremonyResult {
    if !withdrawal.while_running(Box::new(cancel.clone())) {
        cancel();
    }
    let canceled =
        || CeremonyResult::Canceled("the request was withdrawn or its time ran out".into());
    match next(ceremony.wait()) {
        // The prompt ended because it was canceled here.
        Ok(MacOutcome::Error { .. }) if withdrawal.is_withdrawn() => canceled(),
        Ok(outcome) => result_of(ceremony, outcome),
        Err(RecvTimeoutError::Disconnected) => {
            CeremonyResult::Failed("the passkey prompt went away".into())
        }
        Err(RecvTimeoutError::Timeout) => {
            cancel();
            match next(CANCEL_WAIT) {
                Ok(MacOutcome::Error { .. }) | Err(_) => canceled(),
                Ok(outcome) => result_of(ceremony, outcome),
            }
        }
    }
}

/// Performs the passkey ceremonies of the user's Android until `stop`, reconnecting to the
/// service whenever the connection ends. Each ceremony runs on a thread of its own.
pub fn serve(
    mut connector: Box<dyn Connector>,
    mut starts: Box<dyn dsa_host_core::follower::ServiceStarts>,
    perform: Perform,
    stop: dsa_transport::Stop,
    log: Log,
) {
    let run: PasskeyRun =
        Arc::new(move |id, ceremony, cancel| perform(id, ceremony.clone(), cancel));
    follow_passkeys(&mut *connector, &mut *starts, &FOLLOWING, &run, &stop, &log);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app_ceremony(create: bool) -> Ceremony {
        Ceremony {
            create,
            rp_id: "bank.example".into(),
            client_data_json: br#"{"androidPackageName":"com.example.notes","challenge":"AQID","crossOrigin":false,"origin":"android:apk-key-hash:abc","type":"webauthn.get"}"#.to_vec(),
            origin: "android:apk-key-hash:abc".into(),
            ..Ceremony::default()
        }
    }

    fn mac_ceremony(create: bool) -> Ceremony {
        let kind = if create {
            "webauthn.create"
        } else {
            "webauthn.get"
        };
        Ceremony {
            create,
            rp_id: "bank.example".into(),
            client_data_json: webauthn_client_data(kind, &[1, 2, 3], "https://bank.example")
                .into_bytes(),
            origin: "https://bank.example".into(),
            ..Ceremony::default()
        }
    }

    /// A prompt that stands in for the Mac's: it counts its cancels, ends with an error once
    /// canceled, and records each wait it is asked for. `before` runs at the first wait, as the
    /// person looks at the prompt.
    struct FakePrompt {
        cancels: Arc<std::sync::atomic::AtomicUsize>,
        ended: Arc<std::sync::Mutex<bool>>,
        waits: Vec<Duration>,
    }

    impl FakePrompt {
        fn new() -> FakePrompt {
            FakePrompt {
                cancels: Arc::default(),
                ended: Arc::default(),
                waits: Vec::new(),
            }
        }

        fn cancel(&self) -> impl Fn() + Clone + Send + 'static {
            let (cancels, ended) = (Arc::clone(&self.cancels), Arc::clone(&self.ended));
            move || {
                cancels.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                *ended.lock().unwrap() = true;
            }
        }

        fn canceled(&self) -> usize {
            self.cancels.load(std::sync::atomic::Ordering::SeqCst)
        }

        /// The next outcome: the error a canceled prompt ends with, else `answer` or a time
        /// that ran out.
        fn next(
            &mut self,
            wait: Duration,
            answer: Option<MacOutcome>,
        ) -> Result<MacOutcome, RecvTimeoutError> {
            self.waits.push(wait);
            if *self.ended.lock().unwrap() {
                return Ok(MacOutcome::Error {
                    domain: AUTHORIZATION_ERROR_DOMAIN.into(),
                    code: 1001,
                    message: "canceled".into(),
                });
            }
            answer.ok_or(RecvTimeoutError::Timeout)
        }
    }

    #[test]
    fn fr26_a_withdrawal_cancels_the_mac_prompt_from_its_own_thread_and_the_wait_is_one() {
        let ceremony = mac_ceremony(false);
        let withdrawal = Cancel::new();
        let mut prompt = FakePrompt::new();
        let cancel = prompt.cancel();
        let result = await_prompt(&ceremony, &withdrawal, cancel, |wait| {
            // Android withdraws while the person looks at the prompt: the withdrawal itself
            // cancels it, before the wait below looks at anything.
            if prompt.waits.is_empty() {
                withdrawal.withdraw();
                assert_eq!(
                    prompt.canceled(),
                    1,
                    "the withdrawal did not cancel the prompt"
                );
            }
            prompt.next(wait, None)
        });
        assert!(matches!(result, CeremonyResult::Canceled(_)), "{result:?}");
        assert_eq!(prompt.canceled(), 1);
        // One wait, as long as the relying party allows: never a short look on a timer.
        assert_eq!(prompt.waits, vec![ceremony.wait()]);
    }

    #[test]
    fn fr26_a_mac_prompt_withdrawn_before_its_wait_is_canceled_at_once() {
        let ceremony = mac_ceremony(true);
        let withdrawal = Cancel::new();
        withdrawal.withdraw();
        let mut prompt = FakePrompt::new();
        let cancel = prompt.cancel();
        let result = await_prompt(&ceremony, &withdrawal, cancel, |wait| {
            prompt.next(wait, None)
        });
        assert!(matches!(result, CeremonyResult::Canceled(_)), "{result:?}");
        assert_eq!(prompt.canceled(), 1);
        assert_eq!(prompt.waits, vec![ceremony.wait()]);
    }

    #[test]
    fn nfr3_a_mac_prompt_whose_time_runs_out_is_canceled_and_given_the_cancel_wait() {
        let ceremony = mac_ceremony(false);
        let withdrawal = Cancel::new();
        let mut prompt = FakePrompt::new();
        let cancel = prompt.cancel();
        let result = await_prompt(&ceremony, &withdrawal, cancel, |wait| {
            prompt.next(wait, None)
        });
        assert!(matches!(result, CeremonyResult::Canceled(_)), "{result:?}");
        assert_eq!(prompt.canceled(), 1);
        assert_eq!(prompt.waits, vec![ceremony.wait(), CANCEL_WAIT]);
    }

    #[test]
    fn fr26_an_answered_mac_prompt_is_waited_for_once_and_not_canceled() {
        let ceremony = mac_ceremony(false);
        let withdrawal = Cancel::new();
        let mut prompt = FakePrompt::new();
        let cancel = prompt.cancel();
        let answer = MacOutcome::Asserted {
            credential_id: vec![1],
            authenticator_data: vec![2],
            signature: vec![3],
            user_handle: vec![4],
            client_data_json: ceremony.client_data_json.clone(),
        };
        let expected = result_of(&ceremony, answer.clone());
        let result = await_prompt(&ceremony, &withdrawal, cancel, |wait| {
            prompt.next(wait, Some(answer.clone()))
        });
        assert_eq!(result, expected);
        assert!(matches!(result, CeremonyResult::Asserted { .. }));
        assert_eq!(prompt.canceled(), 0);
        assert_eq!(prompt.waits, vec![ceremony.wait()]);
    }

    #[test]
    fn fr36_client_data_follows_webauthns_serialization() {
        assert_eq!(
            webauthn_client_data("webauthn.get", &[1, 2, 3], "https://bank.example"),
            r#"{"type":"webauthn.get","challenge":"AQID","origin":"https://bank.example","crossOrigin":false}"#
        );
    }

    #[test]
    fn fr36_the_mac_performs_only_what_it_can_sign_for() {
        assert_eq!(
            mac_client_data(&mac_ceremony(false)),
            Ok(MacClientData {
                challenge: vec![1, 2, 3],
                origin: "https://bank.example".into()
            })
        );
        // Client data macOS would write differently: refused before any prompt.
        assert_eq!(
            mac_client_data(&app_ceremony(false)),
            Err(CeremonyResult::Unavailable(OWN_CLIENT_DATA.into()))
        );
        // A browser's own hash cannot be signed by macOS.
        let mut hash_only = mac_ceremony(false);
        hash_only.client_data_json.clear();
        hash_only.client_data_hash = vec![9; 32];
        assert!(matches!(
            mac_client_data(&hash_only),
            Err(CeremonyResult::Unavailable(_))
        ));
        // Client data of the other ceremony is not this one's.
        let mut wrong_kind = mac_ceremony(true);
        wrong_kind.create = false;
        assert!(matches!(
            mac_client_data(&wrong_kind),
            Err(CeremonyResult::Failed(_))
        ));
        // A relying party that takes no ES256.
        let mut rsa_only = mac_ceremony(true);
        rsa_only.algorithms = vec![-257];
        assert!(matches!(
            mac_client_data(&rsa_only),
            Err(CeremonyResult::NotAllowed(_))
        ));
    }

    #[test]
    fn fr36_a_mac_result_over_other_client_data_is_never_a_success() {
        let ceremony = mac_ceremony(false);
        let asserted = |client_data_json: Vec<u8>| MacOutcome::Asserted {
            credential_id: vec![1],
            authenticator_data: vec![2],
            signature: vec![3],
            user_handle: vec![4],
            client_data_json,
        };
        assert_eq!(
            result_of(&ceremony, asserted(ceremony.client_data_json.clone())),
            CeremonyResult::Asserted {
                credential_id: vec![1],
                authenticator_data: vec![2],
                signature: vec![3],
                user_handle: vec![4],
            }
        );
        assert!(matches!(
            result_of(&ceremony, asserted(b"{}".to_vec())),
            CeremonyResult::Failed(_)
        ));
        let registered = MacOutcome::Registered {
            credential_id: vec![1],
            attestation_object: vec![2],
            client_data_json: ceremony.client_data_json.clone(),
        };
        assert!(
            matches!(result_of(&ceremony, registered), CeremonyResult::Failed(_)),
            "a passkey made when asked to use one is a failure"
        );
        let created = mac_ceremony(true);
        let registered = MacOutcome::Registered {
            credential_id: vec![1],
            attestation_object: vec![2],
            client_data_json: created.client_data_json.clone(),
        };
        assert!(matches!(
            result_of(&created, registered),
            CeremonyResult::Created { .. }
        ));
    }

    #[test]
    fn fr36_the_macs_errors_map_to_webauthns() {
        assert!(matches!(
            error_result(AUTHORIZATION_ERROR_DOMAIN, 1001, "The user canceled."),
            CeremonyResult::Canceled(_)
        ));
        assert!(matches!(
            error_result(
                AUTHORIZATION_ERROR_DOMAIN,
                1004,
                "Application with identifier X is not associated with domain bank.example"
            ),
            CeremonyResult::Unavailable(_)
        ));
        assert!(matches!(
            error_result(AUTHORIZATION_ERROR_DOMAIN, 1004, "Request failed."),
            CeremonyResult::NotAllowed(_)
        ));
        assert!(matches!(
            error_result(
                AUTHORIZATION_ERROR_DOMAIN,
                1006,
                "Matched an excluded credential."
            ),
            CeremonyResult::NotAllowed(_)
        ));
        assert!(matches!(
            error_result("NSCocoaErrorDomain", 4, "Something"),
            CeremonyResult::Failed(_)
        ));
    }
}
