//! The cold store of a build node started by a test: the fake S3 the node reads through its read
//! path, written as a `[cold_store]` of kind `s3` beside the other files of [`Files`].

use crate::files::Files;

impl Files {
    /// The lines of a `[cold_store]` of kind `s3` over the bucket of the fake S3 at `endpoint`, with
    /// a key file of its own beside the key file: the upstream of a build node, which is S3 alone.
    pub fn cold_s3(&self, endpoint: &str) -> String {
        let credentials = self.secret("cold.credentials", "cold-key\ncold-secret\n");
        format!(
            "kind = \"s3\"\nbucket = \"tier-cold\"\nendpoint = \"{endpoint}\"\n\
             credentials_file = \"{}\"",
            credentials.display()
        )
    }
}
