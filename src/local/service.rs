use crate::constants::LIBRARY_PROVIDER_ID;
use crate::plugin::errors::PluginError;
use crate::plugin::library_provider::LibraryProviderSignals;
use crate::types::app::{
    self, EulaEntry, InstalledApp, ItemMetadata, LaunchOption, PlaytronImage, PlaytronProvider,
    ProviderItem, ReleaseState,
};
use crate::types::cloud_sync::CloudPath;
use crate::types::results::ResultWithError;
use crate::utils::move_game::{
    check_destination, copy_folder_with_progress, discard_copy, handle_leftovers, is_same_folder,
    switch_folders,
};
use crate::utils::system::get_folder_name;
use futures::future;
use futures_util::StreamExt;
use parking_lot::Mutex;
use rsa::pkcs1::EncodeRsaPublicKey;
use rsa::pkcs8::LineEnding;
use rsa::{RsaPrivateKey, RsaPublicKey};
use std::collections::BTreeMap;
use std::path::Path;
use std::vec;
use tokio_util::sync::CancellationToken;
use zbus::fdo;
use zbus::object_server::SignalEmitter;

use super::connector::LocalConnector;

pub const DEFAULT_RELEASE_DATE: u64 = 0;

lazy_static::lazy_static! {
    static ref MOVE_CANCELLATION_TOKEN: Mutex<Option<CancellationToken>> = Mutex::default();
}

/// Fails if another game, or a folder of the person's own, is at `to`. A game is known by the name of
/// its folder here, so only its data tells two apart.
async fn check_same_game(from: &Path, to: &Path) -> ResultWithError<()> {
    let info = |folder: &Path| std::fs::read(folder.join("gameinfo.yaml")).ok();
    let is_this_game = info(to).is_some_and(|there| Some(there) == info(from));
    Ok(check_destination(from, to, is_this_game).await?)
}

#[derive(Clone)]
pub struct LocalService {
    rsa: RsaPrivateKey,
    connector: LocalConnector,
}

impl LocalService {
    pub fn new() -> Self {
        let connector = LocalConnector {};
        let mut rng = rand::thread_rng();
        let rsa = RsaPrivateKey::new(&mut rng, 2048).expect("failed to generate new key");
        Self { rsa, connector }
    }

    pub fn get_public_key(&self) -> String {
        let public_key = RsaPublicKey::from(&self.rsa);
        public_key
            .to_pkcs1_pem(LineEnding::LF)
            .map(|pem| pem.to_string())
            .unwrap_or_else(|e| {
                log::warn!("Failed to convert public key to PEM: {}", e);
                String::new()
            })
    }

    pub async fn _get_provider_item(&self, app_id: &str) -> ResultWithError<ProviderItem> {
        let metadata = self.connector.load_metadata(app_id).await?;
        Ok(ProviderItem {
            id: app_id.to_string(),
            name: metadata
                .get("name")
                .and_then(|n| n.as_str())
                .unwrap_or(app_id)
                .to_string(),
            provider: LIBRARY_PROVIDER_ID.to_string(),
            app_type: crate::types::app::AppType::Game,
            release_date: DEFAULT_RELEASE_DATE,
            release_state: ReleaseState::Released,
        })
    }

    pub async fn get_provider_item(&self, app_id: &str) -> ResultWithError<ProviderItem> {
        self._get_provider_item(app_id).await
    }

    pub async fn get_provider_items(&self) -> ResultWithError<Vec<ProviderItem>> {
        let results = future::join_all(
            self.connector
                .list_apps()
                .await?
                .into_iter()
                .map(|app_id| async move { self._get_provider_item(&app_id.clone()).await }),
        )
        .await;

        Ok(results.into_iter().filter_map(Result::ok).collect())
    }

    pub fn get_images(&self, metadata: BTreeMap<String, serde_yaml::Value>) -> Vec<PlaytronImage> {
        let mut images = Vec::new();
        if let Some(image_url) = metadata.get("image").and_then(|img| img.as_str()) {
            images.push(PlaytronImage {
                image_type: "landscape".to_string(),
                url: image_url.to_owned(),
                source: "local".to_string(),
                alt: "".to_string(),
            })
        }
        images
    }

    pub async fn get_item_metadata(&self, app_id: &str) -> ResultWithError<String> {
        let metadata = self.connector.load_metadata(app_id).await?;
        let item_meta = ItemMetadata {
            id: app_id.to_owned(),
            name: metadata
                .get("name")
                .and_then(|n| n.as_str())
                .unwrap_or(app_id)
                .to_owned(),
            app_type: crate::types::app::PlaytronAppType::Game,
            providers: vec![PlaytronProvider {
                namespace: LIBRARY_PROVIDER_ID.to_string(),
                provider: LIBRARY_PROVIDER_ID.to_string(),
                provider_app_id: app_id.to_owned(),
                store_id: app_id.to_owned(),
                product_store_link: "".to_string(),
                parent_store_id: None,
                last_imported_timestamp: None,
                known_dlc_store_ids: vec![],
            }],
            summary: "".to_string(),
            description: "".to_string(),
            slug: app_id.to_owned(),
            developers: vec![],
            publishers: vec![],
            tags: vec![],
            use_container_runtime: metadata
                .get("runtime")
                .and_then(|r| r.as_bool())
                .is_none_or(|r| r),
            images: self.get_images(metadata),
        };
        Ok(serde_json::to_string(&item_meta)?)
    }

    pub async fn get_installed_apps(&self) -> ResultWithError<Vec<InstalledApp>> {
        self.connector.list_installed_apps().await
    }

    pub async fn get_post_install_steps(&self, app_id: &str) -> fdo::Result<String> {
        log::info!("Get post install steps for {}", app_id);
        Ok("[]".to_string())
    }

    pub async fn get_eulas(
        &self,
        app_id: &str,
        country: &str,
        locale: &str,
    ) -> fdo::Result<Vec<EulaEntry>> {
        log::info!(
            "Get eulas for {} (Country: {}, locale: {})",
            app_id,
            country,
            locale
        );
        Ok(vec![])
    }

    pub async fn pre_launch_hook(
        &self,
        app_id: String,
        using_offline_mode: bool,
    ) -> fdo::Result<Vec<String>> {
        log::info!(
            "pre launch hook for app_id {} (offline mode: {})",
            &app_id,
            using_offline_mode
        );

        Ok(vec![])
    }

    pub async fn get_launch_options(&self, app_id: &str) -> ResultWithError<Vec<LaunchOption>> {
        log::info!("get launch options for {}", app_id);
        let metadata = self.connector.load_metadata(app_id).await?;
        if let Some(executable) = metadata.get("executable").and_then(|exe| exe.as_str()) {
            Ok(vec![LaunchOption {
                description: "Launch".to_string(),
                executable: executable.to_owned(),
                working_directory: "".to_string(),
                environment: vec![],
                arguments: "".to_string(),
                hardware_tags: vec![],
                launch_type: app::LaunchType::Game,
            }])
        } else {
            Ok(vec![])
        }
    }
    pub async fn cancel_move_item(&self) -> fdo::Result<()> {
        if let Some(token) = MOVE_CANCELLATION_TOKEN.lock().as_ref() {
            token.cancel();
        }
        Ok(())
    }

    pub async fn move_item(
        &self,
        app_id: String,
        base_path: String,
        emitter: SignalEmitter<'_>,
    ) -> ResultWithError<String> {
        log::info!("Move {} to {}", app_id, base_path);
        let from = self.connector.find_app(&app_id)?.ok_or("App not found")?;
        let folder_name =
            get_folder_name(from.clone()).ok_or("Failed to get folder name from source path")?;
        let to = Path::new(&base_path).join(folder_name);
        let install_folder = to.to_str().ok_or("Invalid destination path")?.to_string();
        log::info!("Moving from {from:?} to {to:?}");

        let cancellation = CancellationToken::new();
        {
            let mut lock = MOVE_CANCELLATION_TOKEN.lock();
            if lock.is_some() {
                return Err(PluginError::DownloadInProgress.into());
            }
            *lock = Some(cancellation.clone());
        }

        handle_leftovers(&to).await;
        if let Err(err) = check_same_game(&from, &to).await {
            *MOVE_CANCELLATION_TOKEN.lock() = None;
            return Err(err);
        }

        let emitter = emitter.into_owned();
        let moved_to = install_folder.clone();
        tokio::spawn(async move {
            let moved = Self::move_game(&app_id, &from, &to, cancellation, &emitter).await;
            *MOVE_CANCELLATION_TOKEN.lock() = None;
            let sent = match moved {
                Ok(()) => emitter.move_item_completed(app_id, moved_to).await,
                Err(err) => {
                    log::error!("Could not move {app_id} to {to:?}: {err}");
                    emitter.move_item_failed(app_id, err.to_string()).await
                }
            };
            if let Err(err) = sent {
                log::error!("Could not report the end of a move: {err}");
            }
        });
        Ok(install_folder)
    }

    async fn move_game(
        app_id: &str,
        from: &Path,
        to: &Path,
        cancellation: CancellationToken,
        emitter: &SignalEmitter<'_>,
    ) -> ResultWithError<()> {
        if is_same_folder(from, to).await {
            return Ok(());
        }
        let mut progress = copy_folder_with_progress(from, to, cancellation);
        while let Some(progress) = progress.next().await {
            let _ = emitter
                .move_item_progressed(app_id.to_owned(), progress?.into())
                .await;
        }
        // One can have been added there meanwhile
        if let Err(err) = check_same_game(from, to).await {
            discard_copy(to).await;
            return Err(err);
        }
        switch_folders(from, to).await?;
        Ok(())
    }

    pub async fn uninstall(&self, app_id: &str) -> fdo::Result<()> {
        log::info!("Uninstall {}", app_id);
        match self.connector.uninstall(app_id).await {
            Ok(_) => Ok(()),
            Err(e) => Err(fdo::Error::Failed(format!("{}", e))),
        }
    }

    pub async fn get_save_path_patterns(
        &self,
        app_id: &str,
        platform: &str,
    ) -> fdo::Result<Vec<CloudPath>> {
        log::info!(
            "Get save path patterns {} for platform {}",
            app_id,
            platform
        );
        Ok(Vec::new())
    }

    pub async fn import(&self, app_id: &str, install_folder: &str) -> fdo::Result<()> {
        log::info!("Import {} from {}", app_id, install_folder);
        Ok(())
    }
}

#[cfg(test)]
#[path = "move_item_tests.rs"]
mod move_item_tests;
