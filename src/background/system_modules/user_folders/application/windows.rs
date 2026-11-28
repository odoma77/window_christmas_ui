use std::{path::PathBuf, sync::Arc, time::Duration};

use notify_debouncer_full::{
    DebounceEventResult, Debouncer, NoCache, new_debouncer_opt,
    notify::{Config, ReadDirectoryChangesWatcher, RecursiveMode},
};
use seelen_core::system_state::FolderType;
use tauri::Manager;

use crate::{
    app::get_app_handle,
    error::Result,
    system_modules::user_folders::domain::{
        UserFoldersEvent, UserFoldersSystem, is_relevant_change,
    },
};

const WATCHER_DEBOUNCE: Duration = Duration::from_secs(1);

pub struct WindowsUserFolders {
    /// One per watched folder, dropping them stops the watching.
    watchers: Vec<Debouncer<ReadDirectoryChangesWatcher, NoCache>>,
}

impl UserFoldersSystem for WindowsUserFolders {
    fn create() -> Self {
        Self {
            watchers: Vec::new(),
        }
    }

    fn init<F>(&mut self, folders: &[(FolderType, PathBuf)], on_event: F) -> Result<()>
    where
        F: Fn(UserFoldersEvent) + Send + Sync + 'static,
    {
        let on_event = Arc::new(on_event);
        for (folder, path) in folders {
            match watch_folder(*folder, path, on_event.clone()) {
                Ok(watcher) => self.watchers.push(watcher),
                Err(err) => {
                    log::error!("Failed to watch user folder {folder:?} ({path:?}): {err:?}")
                }
            }
        }
        Ok(())
    }

    fn folder_path(&self, folder: FolderType) -> Option<PathBuf> {
        let resolver = get_app_handle().path();
        match folder {
            FolderType::Recent => {
                Some(resolver.data_dir().ok()?.join("Microsoft\\Windows\\Recent"))
            }
            FolderType::Desktop => resolver.desktop_dir().ok(),
            FolderType::Downloads => resolver.download_dir().ok(),
            FolderType::Documents => resolver.document_dir().ok(),
            FolderType::Pictures => resolver.picture_dir().ok(),
            FolderType::Videos => resolver.video_dir().ok(),
            FolderType::Music => resolver.audio_dir().ok(),
        }
    }
}

fn watch_folder<F>(
    folder: FolderType,
    path: &PathBuf,
    on_event: Arc<F>,
) -> Result<Debouncer<ReadDirectoryChangesWatcher, NoCache>>
where
    F: Fn(UserFoldersEvent) + Send + Sync + 'static,
{
    let base = path.clone();
    // No file id cache: the default one (`FileIdMap`) opens every file of the whole tree when
    // the watch starts, with no depth limit nor ignore list. On folders holding big trees
    // (build outputs, node_modules under Desktop) that kept a core busy for ~10 min on every
    // start. File ids only serve rename tracking, which this module doesn't use.
    let mut debouncer = new_debouncer_opt::<_, ReadDirectoryChangesWatcher, NoCache>(
        WATCHER_DEBOUNCE,
        None,
        move |result: DebounceEventResult| match result {
            Ok(events) => {
                // events without paths (e.g. rescan requests) are always relevant
                let relevant = events.iter().any(|event| {
                    event.paths.is_empty()
                        || event
                            .paths
                            .iter()
                            .any(|changed| is_relevant_change(&base, changed, folder))
                });
                if relevant {
                    on_event(UserFoldersEvent::FolderChanged { folder });
                }
            }
            Err(errors) => log::error!("Folder Watcher Error for {folder:?}: {errors:?}"),
        },
        NoCache::new(),
        Config::default(),
    )?;
    debouncer.watch(path, RecursiveMode::Recursive)?;
    Ok(debouncer)
}
