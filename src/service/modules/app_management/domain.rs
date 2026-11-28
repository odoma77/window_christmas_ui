use crate::error::Result;

/// OS contract of the app management module.
pub trait AppManagementSystem: Sized + Send + Sync {
    /// Builds the native struct. Never fails: no OS calls here.
    fn create() -> Self;

    /// Launches Seelen UI on the interactive session, with the user's (non elevated) token.
    fn launch_app(&self) -> Result<()>;

    /// Kills every Seelen UI process of the current OS user session.
    fn kill_app_instances(&self) -> Result<()>;

    /// Writes a minidump (all threads' stacks) of every Seelen UI process of the current session
    /// into `dir`, to find where a hung app was stuck. Returns the files written (none when no
    /// process is alive: the app crashed or exited instead of hanging).
    fn dump_app_instances(&self, dir: &std::path::Path) -> Result<Vec<std::path::PathBuf>>;
}
