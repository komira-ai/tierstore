//! The steps of the systemd arm over the fake machine of [`fake`]: the update from one instance
//! to the other, the rollbacks, a first install, the boot step, `uninstall`, the binary the units
//! run, the refusal of a node that still runs the second unit (`tierstore-fs`), the record that a
//! force left, a step run again after a crash at every call, the refusals of the session, and the
//! record of an update a force ended.

mod after_force_tests;
mod binary_tests;
mod boot_tests;
mod crash_tests;
mod cutover_tests;
mod drain_tests;
pub(in crate::server::update_hook) mod fake;
mod forced_tests;
mod mount_check_tests;
mod old_layout_tests;
mod prepare_tests;
mod rollback_tests;
mod service_tests;
mod session_tests;
mod stale_tests;
mod update_tests;
