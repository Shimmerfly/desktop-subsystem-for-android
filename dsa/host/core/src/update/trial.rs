//! The first boot of a new image, and going back when it fails.
//!
//! Only the guest's own boot decides a trial: the image is given up only when Android ran and
//! did not finish starting ([`Boot::image_to_blame`]). A start the host could not make (its
//! disk, hypervisor or memory) leaves the image on trial. And the image goes back only to one
//! whose Android this host can talk to ([`ImageStore::way_back_problem`]); when there is none,
//! the new image is kept, its failure is recorded so that a newer image may replace it, and
//! the reason it did not start is reported.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::policy::InstalledImage;
use super::store::ImageStore;
use super::UpdateError;

/// Boots the guest from an image folder.
pub trait Boot {
    /// Starts the guest from `image_dir` and returns once it has finished booting, or an
    /// error with the cause when it has not within `timeout`.
    fn boot(
        &mut self,
        image: &InstalledImage,
        image_dir: &Path,
        timeout: Duration,
    ) -> Result<(), String>;
    /// Stops the guest, whatever state it is in.
    fn halt(&mut self);
    /// Whether the failure [`boot`](Self::boot) just reported says anything about the image:
    /// true only when the guest ran Android and Android did not finish starting.
    fn image_to_blame(&self) -> bool {
        true
    }
    /// Called with `true` once a failed image is being given up and the previous one is about
    /// to boot, and with `false` once that boot has ended. In between the guest belongs to
    /// the rollback: a stop asked for meanwhile waits until it is over, so that what the user
    /// is left with is the previous image, not nothing.
    fn rolling_back(&mut self, _on: bool) {}
}

/// How a start ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The current image booted. `confirmed` is set when it was a new image on trial.
    Booted {
        image: InstalledImage,
        confirmed: bool,
    },
    /// The new image did not boot; the previous one did, and is current again.
    RolledBack {
        failed: InstalledImage,
        reason: String,
        image: InstalledImage,
    },
    /// The new image did not boot, and the previous one is current again but did not finish
    /// booting either, for `why`. It stays current: it booted here before, so the next start
    /// boots it again, and the failed image is not tried again.
    RolledBackNotReady {
        failed: InstalledImage,
        reason: String,
        image: InstalledImage,
        why: String,
    },
    /// The new image did not boot and there is no image to go back to: it was the first
    /// one since an installation without a bundled image.
    GaveUp {
        failed: InstalledImage,
        reason: String,
    },
    /// The image on trial did not get ready, for a cause that says nothing about it. The guest
    /// keeps running, and the image stays on trial: neither kept nor given up.
    Undecided {
        image: InstalledImage,
        reason: String,
    },
    /// The new image did not boot, for `reason`, but the previous one cannot be gone back to,
    /// for `no_way_back`: this host could not talk to it, or there is none. The new image
    /// stays current and on trial, so the next start tries it again, and its failure is
    /// recorded ([`ImageStore::fail_trial`]), so a newer image replaces it.
    KeptNoWayBack {
        image: InstalledImage,
        reason: String,
        no_way_back: String,
    },
}

/// Starts the current image. A new image on trial that does not boot within `timeout` is
/// stopped and given up, and the previous image is started instead, when this host can talk
/// to it.
pub fn start(
    store: &ImageStore,
    guest: &mut dyn Boot,
    timeout: Duration,
) -> Result<Outcome, UpdateError> {
    let schema = dsa_protocol::SCHEMA_HASH_HEX;
    let state = store.state()?;
    let dir: PathBuf = store.image_dir(&state.current.version);
    match guest.boot(&state.current, &dir, timeout) {
        Ok(()) => {
            store.confirm()?;
            record_schema(store, &state.current.version, schema);
            Ok(Outcome::Booted {
                image: state.current,
                confirmed: state.on_trial,
            })
        }
        Err(reason) if state.on_trial && !guest.image_to_blame() => Ok(Outcome::Undecided {
            image: state.current,
            reason,
        }),
        Err(reason) if state.on_trial => {
            if let Some(no_way_back) = store.way_back_problem(schema)? {
                // The guest is left as it is: the image stays, and its own account of the
                // failed boot is what the user needs. The failure is recorded, so that a newer
                // image replaces it instead of waiting for a trial that cannot succeed.
                store.fail_trial(&reason)?;
                return Ok(Outcome::KeptNoWayBack {
                    image: state.current,
                    reason,
                    no_way_back,
                });
            }
            guest.rolling_back(true);
            guest.halt();
            let image = match store.roll_back_because(&reason) {
                Ok(image) => image,
                Err(error) => {
                    guest.rolling_back(false);
                    return Err(error);
                }
            };
            if !store.has_image(&image.version) {
                guest.rolling_back(false);
                return Ok(Outcome::GaveUp {
                    failed: state.current,
                    reason,
                });
            }
            let booted = guest.boot(&image, &store.image_dir(&image.version), timeout);
            guest.rolling_back(false);
            Ok(match booted {
                Ok(()) => {
                    record_schema(store, &image.version, schema);
                    Outcome::RolledBack {
                        failed: state.current,
                        reason,
                        image,
                    }
                }
                Err(why) => Outcome::RolledBackNotReady {
                    failed: state.current,
                    reason,
                    image,
                    why,
                },
            })
        }
        Err(reason) => Err(UpdateError::Store(format!(
            "{} did not boot: {reason}",
            state.current.version
        ))),
    }
}

/// Records that `version` talked to this host, saying so in the log when that cannot be kept:
/// the boot itself succeeded, so it is not failed for it.
fn record_schema(store: &ImageStore, version: &str, schema: &str) {
    if let Err(error) = store.record_schema(version, schema) {
        eprintln!(
            "update: Android {version} started, but that it talks to this DSA is not recorded: \
             {error}"
        );
    }
}
