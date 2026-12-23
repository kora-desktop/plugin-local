//! Moves a game between two temporary folders: whatever goes wrong, one whole copy stays.

use super::*;
use crate::constants::LIBRARY_SUBDIR;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use tempfile::TempDir;
use tokio::net::UnixStream;
use zbus::{connection::Builder, Connection, MessageStream};

// They share the process's data folder, and one move at a time is possible
static MOVES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

fn set_mode(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn assert_game_in(folder: &Path) {
    let read = |file: &str| std::fs::read_to_string(folder.join(file)).unwrap();
    assert_eq!(read("game.bin"), "the whole game");
    assert_eq!(read("saves/slot1.dat"), "the newest save");
}

/// A folder with the names of the game's files, but older and with other contents.
fn write_own_folder(folder: &Path) {
    for file in ["game.bin", "saves/slot1.dat"] {
        write(&folder.join(file), "my own");
        let file = std::fs::File::options().write(true).open(folder.join(file));
        let written = std::time::SystemTime::now() - std::time::Duration::from_secs(86_400);
        file.unwrap().set_modified(written).unwrap();
    }
}

fn assert_own_folder(folder: &Path) {
    for file in ["game.bin", "saves/slot1.dat"] {
        let content = std::fs::read_to_string(folder.join(file)).unwrap();
        assert_eq!(content, "my own");
    }
}

fn entries(folder: &Path) -> usize {
    std::fs::read_dir(folder).map_or(0, |entries| entries.count())
}

/// Two ends of a private connection, without a bus.
async fn connect() -> (Connection, Connection) {
    let (ours, theirs) = UnixStream::pair().unwrap();
    let server = Builder::unix_stream(ours).p2p();
    let server = server.server(zbus::Guid::generate()).unwrap();
    let client = Builder::unix_stream(theirs).p2p();
    tokio::try_join!(server.build(), client.build()).unwrap()
}

/// Waits for the signal that ends a move: the new folder, or the error.
async fn ended(signals: &mut MessageStream) -> Result<String, String> {
    let ended = async {
        while let Some(message) = signals.next().await {
            let message = message.unwrap();
            let member = message.header().member().unwrap().to_string();
            if member == "MoveItemProgressed" {
                continue;
            }
            let (_, text): (String, String) = message.body().deserialize().unwrap();
            return match member.as_str() {
                "MoveItemCompleted" => Ok(text),
                _ => Err(text),
            };
        }
        panic!("the connection has ended");
    };
    let limit = std::time::Duration::from_secs(20);
    let ended = tokio::time::timeout(limit, ended).await;
    ended.expect("the end of the move is not reported")
}

struct Setup {
    service: LocalService,
    _games: TempDir,
    from: PathBuf,
    to: PathBuf,
    server: Connection,
    signals: MessageStream,
}

/// The first library is the one in the data folder; the second is on no drive that is scanned.
async fn setup() -> Setup {
    let games = tempfile::tempdir().unwrap();
    std::env::set_var("XDG_DATA_HOME", games.path().join("first"));
    let folder = |drive: &str| {
        games
            .path()
            .join(drive)
            .join(LIBRARY_SUBDIR)
            .join("test-game")
    };
    let (from, to) = (folder("first"), folder("second"));
    write(&from.join("game.bin"), "the whole game");
    write(&from.join("saves/slot1.dat"), "the newest save");
    write(&from.join("gameinfo.yaml"), "name: Game");

    let (server, client) = connect().await;
    Setup {
        service: LocalService::new(),
        _games: games,
        from,
        to,
        server,
        signals: MessageStream::from(client),
    }
}

impl Setup {
    async fn start(&self) -> Result<String, String> {
        let emitter = SignalEmitter::new(&self.server, "/test").unwrap();
        let base = self.to.parent().unwrap().to_str().unwrap().to_owned();
        let started = self.service.move_item("test-game".into(), base, emitter);
        started.await.map_err(|err| err.to_string())
    }

    async fn move_and_wait(&mut self) -> Result<String, String> {
        self.start().await?;
        ended(&mut self.signals).await
    }

    async fn assert_moved(&self) {
        assert_game_in(&self.to);
        // Nothing in the first library is taken for a game anymore
        assert!(!self.from.exists());
        let library = self.from.parent().unwrap();
        let connector = &self.service.connector;
        let installed = connector.list_installed_apps().await.unwrap();
        assert!(!installed
            .iter()
            .any(|app| Path::new(&app.installed_path).starts_with(library)));
        let apps = connector.list_apps().await.unwrap();
        assert!(
            !apps.iter().any(|app| app.contains("test-game")),
            "{apps:?}"
        );
    }

    async fn assert_not_moved(&self) {
        assert_game_in(&self.from);
        let found = self.service.connector.find_app("test-game").unwrap();
        assert_eq!(found.as_deref(), Some(self.from.as_path()));
        assert_eq!(entries(self.from.parent().unwrap()), 1);
    }
}

#[tokio::test]
async fn a_move_takes_the_whole_game() {
    let _one = MOVES.lock().await;
    let mut test = setup().await;

    let moved = test.move_and_wait().await;

    assert_eq!(moved.as_deref(), Ok(test.to.to_str().unwrap()));
    test.assert_moved().await;
    assert_eq!(entries(test.from.parent().unwrap()), 0);
    assert_eq!(entries(test.to.parent().unwrap()), 1);
}

#[tokio::test]
async fn a_failed_copy_keeps_the_old_game() {
    let _one = MOVES.lock().await;
    let mut test = setup().await;
    write(&test.to.join("notes.txt"), "not ours");
    write(&test.to.join("gameinfo.yaml"), "name: Game");
    set_mode(&test.from.join("game.bin"), 0);

    let moved = test.move_and_wait().await;

    set_mode(&test.from.join("game.bin"), 0o644);
    assert!(moved.is_err());
    test.assert_not_moved().await;
    assert!(test.to.join("notes.txt").exists());
    assert_eq!(entries(&test.to), 2);
    assert_eq!(entries(test.to.parent().unwrap()), 1);
}

#[tokio::test]
async fn an_old_folder_that_cannot_be_removed_is_no_failure() {
    let _one = MOVES.lock().await;
    let mut test = setup().await;
    set_mode(&test.from.join("saves"), 0o555);

    let moved = test.move_and_wait().await;

    assert!(moved.is_ok(), "{moved:?}");
    test.assert_moved().await;
    // So that the temporary folder can go
    for entry in std::fs::read_dir(test.from.parent().unwrap()).unwrap() {
        set_mode(&entry.unwrap().path().join("saves"), 0o755);
    }
}

#[tokio::test]
async fn an_old_folder_that_cannot_be_renamed_stays_the_game() {
    let _one = MOVES.lock().await;
    let mut test = setup().await;
    let first = test.from.parent().unwrap().to_owned();
    set_mode(&first, 0o555);

    let moved = test.move_and_wait().await;

    set_mode(&first, 0o755);
    assert!(moved.is_err());
    test.assert_not_moved().await;
    assert_eq!(entries(test.to.parent().unwrap()), 0);
}

#[tokio::test]
async fn a_file_that_only_another_copy_of_the_game_has_is_kept() {
    let _one = MOVES.lock().await;
    let mut test = setup().await;
    write(&test.to.join("notes.txt"), "not ours");
    write(&test.to.join("gameinfo.yaml"), "name: Game");

    test.move_and_wait().await.unwrap();

    test.assert_moved().await;
    let kept = std::fs::read_dir(test.to.parent().unwrap()).unwrap();
    let kept = kept.filter(|entry| entry.as_ref().unwrap().path().join("notes.txt").exists());
    assert_eq!(kept.count(), 1);
}

#[tokio::test]
async fn a_move_to_the_same_folder_keeps_the_game() {
    let _one = MOVES.lock().await;
    let mut test = setup().await;
    std::fs::create_dir_all(test.to.parent().unwrap().parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(test.from.parent().unwrap(), test.to.parent().unwrap()).unwrap();

    let moved = test.move_and_wait().await;

    assert!(moved.is_ok(), "{moved:?}");
    assert_game_in(&test.from);
    assert_eq!(entries(test.from.parent().unwrap()), 1);
}

#[tokio::test]
async fn a_cancelled_move_keeps_the_old_game_and_allows_another() {
    let _one = MOVES.lock().await;
    let mut test = setup().await;

    test.start().await.unwrap();
    test.service.cancel_move_item().await.unwrap();
    let moved = ended(&mut test.signals).await;

    assert_eq!(moved, Err("inc.kora.Error.MoveItemCancelled".into()));
    test.assert_not_moved().await;
    assert_eq!(entries(test.to.parent().unwrap()), 0);
    test.move_and_wait().await.unwrap();
    test.assert_moved().await;
}

#[tokio::test]
async fn a_second_move_is_refused() {
    let _one = MOVES.lock().await;
    let mut test = setup().await;

    test.start().await.unwrap();
    let second = test.start().await.unwrap_err();
    assert_eq!(second, "inc.kora.Error.DownloadInProgress");

    assert!(ended(&mut test.signals).await.is_ok());
    test.assert_moved().await;
}

#[tokio::test]
async fn another_game_at_the_destination_is_left_alone() {
    let _one = MOVES.lock().await;
    let mut test = setup().await;
    write(&test.to.join("gameinfo.yaml"), "name: Another game");

    assert!(test.move_and_wait().await.is_err());

    test.assert_not_moved().await;
    assert_eq!(entries(&test.to), 1);
    assert_eq!(entries(test.to.parent().unwrap()), 1);
}

#[tokio::test]
async fn another_game_that_arrives_during_the_copy_is_left_alone() {
    let _one = MOVES.lock().await;
    let mut test = setup().await;

    // The copy runs once this test waits for its end
    test.start().await.unwrap();
    write(&test.to.join("other.bin"), "another game");
    write(&test.to.join("gameinfo.yaml"), "name: Another game");
    let moved = ended(&mut test.signals).await;

    assert!(moved.is_err(), "{moved:?}");
    test.assert_not_moved().await;
    assert!(test.to.join("other.bin").exists());
    assert_eq!(entries(test.to.parent().unwrap()), 1);
}

#[tokio::test]
async fn a_folder_of_the_person_is_left_alone() {
    let _one = MOVES.lock().await;
    let test = setup().await;
    write_own_folder(&test.to);

    assert!(test.start().await.is_err());

    test.assert_not_moved().await;
    assert_own_folder(&test.to);
    assert_eq!(entries(test.to.parent().unwrap()), 1);
}

#[tokio::test]
async fn a_folder_of_the_person_that_arrives_during_the_copy_is_left_alone() {
    let _one = MOVES.lock().await;
    let mut test = setup().await;

    // The copy runs once this test waits for its end
    test.start().await.unwrap();
    write_own_folder(&test.to);
    let moved = ended(&mut test.signals).await;

    assert!(moved.is_err(), "{moved:?}");
    test.assert_not_moved().await;
    assert_own_folder(&test.to);
    assert_eq!(entries(test.to.parent().unwrap()), 1);
}

#[tokio::test]
async fn another_copy_of_the_game_with_an_older_save_is_kept() {
    let _one = MOVES.lock().await;
    let mut test = setup().await;
    // The same game, played on another computer
    write_own_folder(&test.to);
    write(&test.to.join("gameinfo.yaml"), "name: Game");

    test.move_and_wait().await.unwrap();

    test.assert_moved().await;
    let kept = test.to.with_file_name("test-game (before the move)");
    assert_own_folder(&kept);
    assert_eq!(entries(test.to.parent().unwrap()), 2);
}
