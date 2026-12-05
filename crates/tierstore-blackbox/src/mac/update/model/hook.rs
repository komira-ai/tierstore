//! The update hook of the model's candidate release: what each step does to the model's node, and
//! what it prints (the module docs of [`super`] say what each [`super::Hook`] gets wrong).

use std::path::Path;

use super::{Hook, Model};
use crate::mac::update::{FS_LABEL, FS_PLIST};

/// The looks a step that hangs takes before it gives up: the hook's 1000 looks of a second.
const HANG_LOOKS: u32 = 1000;

/// What a step did: its exit status, its standard output, and the prints that show it running.
pub(super) struct Outcome {
    pub(super) code: i32,
    pub(super) stdout: String,
    pub(super) looks: u32,
}

/// A step's standard output: a line of the hook's own, then its report.
fn report(reason: Option<&str>, retry_after_secs: Option<u64>, detail: &str) -> String {
    let mut json =
        String::from("{\"class\":\"release\",\"reversible\":true,\"promotion_pending\":false");
    if let Some(reason) = reason {
        json.push_str(&format!(",\"reason\":\"{reason}\""));
    }
    if let Some(secs) = retry_after_secs {
        json.push_str(&format!(",\"retry_after_secs\":{secs}"));
    }
    json.push_str(&format!(",\"detail\":\"{detail}\"}}"));
    format!("tierstore update-hook: working\n{json}\n")
}

impl Model {
    pub(super) fn hook_step(&mut self, step: &str, params: &toml::Table) -> Outcome {
        match step {
            "prepare" => self.hook_prepare(),
            "cutover" => self.hook_cutover(params),
            "verify" => self.hook_verify(),
            "cleanup" => self.hook_cleanup(),
            // The one that is left.
            _ => self.hook_rollback(params),
        }
    }

    fn finished(&self, code: i32, stdout: String) -> Outcome {
        Outcome {
            code,
            stdout,
            looks: self.step_looks,
        }
    }

    /// A step that hangs for the looks the hook gives a process that does not answer.
    fn hangs(&self) -> Outcome {
        Outcome {
            code: 1,
            stdout: report(Some("not_ready"), None, "port 9300 does not answer /readyz"),
            looks: HANG_LOOKS,
        }
    }

    /// Whether the hook, given these params, restarts the node and then starts the job of the
    /// two-process layout.
    fn names_fs(&self, params: &toml::Table) -> bool {
        self.hook == Hook::BootsFsJob && params.contains_key("fs_launchd_label")
    }

    /// A step whose program launchd could not run: its job shows `last exit code = 78:
    /// EX_CONFIG`, and the step wrote nothing.
    pub(super) fn not_started(&self) -> Outcome {
        Outcome {
            code: 78,
            stdout: String::new(),
            looks: self.step_looks,
        }
    }

    /// The hook of 0.3.203 boots the job of the two-process layout out, then in: the step it ends
    /// is the one whose bootstrap fails, as it does when the job is disabled.
    fn start_fs(&mut self) -> Option<Outcome> {
        self.jobs.remove(FS_LABEL);
        let ran = self.bootstrap(Path::new(FS_PLIST));
        if ran.ok() {
            return None;
        }
        let detail = format!(
            "launchctl bootstrap system {FS_PLIST} exited 5: {}",
            ran.stderr.trim_end()
        );
        Some(self.finished(1, report(Some("unit_failed"), None, &detail)))
    }

    fn hook_prepare(&mut self) -> Outcome {
        if self.prepare_fails {
            let said = report(
                Some("config_missing"),
                None,
                "there is no configuration file",
            );
            return self.finished(1, said);
        }
        if self.refuses_two_process && !self.node_file_has_fs() {
            let said = report(
                Some("mode_unsupported"),
                None,
                "the file has a mount-provider interface and no fs interface: the two-process layout; nothing was stopped",
            );
            return self.finished(1, said);
        }
        self.in_flight = true;
        self.finished(0, report(None, None, "prepared the staged release"))
    }

    fn hook_cutover(&mut self, params: &toml::Table) -> Outcome {
        if self.hook == Hook::SignalsStopped && self.node_stopped() {
            return self.hangs();
        }
        let fs_named = self.names_fs(params);
        if self.node_answers() & !fs_named & !self.restarts {
            self.hand_over();
        } else {
            self.restart();
        }
        if self.node.is_none() {
            return self.hangs();
        }
        if fs_named && let Some(outcome) = self.start_fs() {
            return outcome;
        }
        self.finished(0, report(None, None, "swapped to the staged release"))
    }

    fn hook_verify(&mut self) -> Outcome {
        if self.verify_fails {
            let said = report(
                Some("wrong_build"),
                None,
                "port 9300 is not answered by the staged release",
            );
            return self.finished(1, said);
        }
        if self.hook == Hook::ReadsAsRoot {
            let said = report(
                Some("not_ready"),
                Some(5),
                "the tree could not be read from the NFS front: Operation not permitted (os error 1)",
            );
            return self.finished(75, said);
        }
        if self.verify_defers > 0 {
            self.verify_defers -= 1;
            let said = report(
                Some("not_ready"),
                self.defer_retry,
                "serves read-only: its cache has not taken the write role yet",
            );
            return self.finished(75, said);
        }
        self.finished(0, report(None, None, "serves on port 9300"))
    }

    fn hook_cleanup(&mut self) -> Outcome {
        if self.cleanup_fails > 0 {
            self.cleanup_fails -= 1;
            let said = report(
                Some("not_confirmed"),
                None,
                "tierstore is not seen to serve the release",
            );
            return self.finished(1, said);
        }
        self.in_flight = false;
        self.finished(0, report(None, None, "tierstore serves alone"))
    }

    fn hook_rollback(&mut self, params: &toml::Table) -> Outcome {
        if self.rollback_fails {
            return self.finished(
                1,
                report(Some("host_failed"), None, "the rollback could not run"),
            );
        }
        if self.hook == Hook::SignalsStopped && self.node_stopped() {
            return self.hangs();
        }
        if !self.in_flight {
            let said = report(None, None, "no update in flight: nothing to roll back");
            return self.finished(0, said);
        }
        self.restart();
        self.in_flight = false;
        if self.names_fs(params)
            && let Some(outcome) = self.start_fs()
        {
            return outcome;
        }
        self.finished(0, report(None, None, "rolled back"))
    }
}
