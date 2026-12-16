use super::WriteError;
use crate::engine::Graph;
use crate::source::{PreferredWorkflow, WriteLock};

impl Graph {
    /// Save the task workflow in `logseq/config.edn`, preserving all bytes outside the edit.
    ///
    /// The current file is read under the graph write lock and replaced only if its bytes still
    /// match. If the file does not exist, the new config is installed without overwriting a
    /// concurrent creation. The setting does not affect the derived index.
    ///
    /// # Errors
    /// Returns an error if the lock cannot be taken, the config cannot be read or parsed, or the
    /// checked file write fails.
    pub fn set_preferred_workflow(&self, workflow: PreferredWorkflow) -> Result<(), WriteError> {
        let _lock = WriteLock::acquire(&self.write_lock_dir, Some(self.write_lock_wait))?;
        Ok(self.source.set_preferred_workflow(workflow)?)
    }
}
