//! Glass material shared by the native widgets (dock, app folder): the compositor glass panel,
//! icon surfaces and the clear-glass capture. See `NATIVE_DOCK_PLAN.md`.

#[cfg(windows)]
pub mod windows_clear;
#[cfg(windows)]
pub mod windows_icons;
#[cfg(windows)]
pub mod windows_paint;
