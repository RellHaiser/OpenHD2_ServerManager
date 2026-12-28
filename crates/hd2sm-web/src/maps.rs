//! The maps a server knows (`docs/02-plan.md` §8.2, §8.6): its `mpmaplist.txt`, and for OpenHD2's server the
//! changes that its mods and its game folder make to it with `Tables\OpenHD2\maps.toml`.
//!
//! OpenHD2 has its mods as archives in the `Mods` folder and reads this table from each, so a map can be
//! there that `mpmaplist.txt` does not name. The official servers read only the list.

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use hd2sm_core::dta;
use hd2sm_core::load_order::{LOAD_ORDER_FILE, LoadOrder, MODS_DIR, Place};
use hd2sm_core::map_tables::{MAPS_TABLE_FILE, MAPS_TABLE_MAX, MapTable};
use hd2sm_core::maplist::{MapCatalog, parse_mpmaplist};
use hd2sm_core::maplist_check::MAP_LIST_FILE;
use hd2sm_core::model::ExeKind;
use hd2sm_core::text::decode_cp1252;

/// What a server can play.
#[derive(Debug, Clone, Default)]
pub struct ServerMaps {
    pub catalog: MapCatalog,
    /// The tables that say anything of a map, the highest first: "MyMod.dta", "the game folder".
    pub tables: Vec<String>,
    /// What is wrong in them, and archives that cannot be read.
    pub problems: Vec<String>,
}

impl ServerMaps {
    /// Where its maps are listed, for messages.
    pub fn listed_in(&self) -> &'static str {
        if self.tables.is_empty() {
            "mpmaplist.txt"
        } else {
            "mpmaplist.txt or the mods' maps.toml"
        }
    }
}

/// The maps of the server in `game_dir`; `None` without an `mpmaplist.txt`, as OpenHD2 has no maps then
/// either. Reads files: not for an async task (see [`of_folder`]).
pub fn read(game_dir: &Path, exe: ExeKind) -> Option<ServerMaps> {
    let list = fs::read(game_dir.join(MAP_LIST_FILE)).ok()?;
    let catalog = parse_mpmaplist(&decode_cp1252(&list));
    Some(with_tables(catalog, game_dir, exe))
}

/// What the tables in `game_dir` make of `catalog`.
pub fn with_tables(mut catalog: MapCatalog, game_dir: &Path, exe: ExeKind) -> ServerMaps {
    let mut maps = ServerMaps::default();
    if exe.is_openhd2() {
        let mut tables = Vec::new();
        // The lowest first, as they count.
        for place in places(game_dir).into_iter().rev() {
            let (label, file, content) = match place {
                Place::Loose => (
                    "the game folder".to_owned(),
                    MAPS_TABLE_FILE.to_owned(),
                    read_loose(game_dir),
                ),
                Place::Archive(name) => {
                    let file = format!("maps.toml in {MODS_DIR}/{name}");
                    let content = read_archived(game_dir, &name);
                    (name, file, content)
                }
            };
            match content {
                Ok(Some(content)) => {
                    let table = MapTable::parse(&content, &file);
                    if !table.is_empty() {
                        maps.tables.insert(0, label);
                        tables.push(table);
                    }
                }
                Ok(None) => {}
                Err(problem) => maps.problems.push(problem),
            }
        }
        maps.problems.extend(catalog.change(tables));
    }
    maps.catalog = catalog;
    maps
}

/// [`read`] away from the async tasks.
pub async fn of_folder(game_dir: PathBuf, exe: ExeKind) -> Option<ServerMaps> {
    tokio::task::spawn_blocking(move || read(&game_dir, exe))
        .await
        .ok()
        .flatten()
}

/// The file or folder at `relative` (its parts between `/`), whatever its case: off Windows OpenHD2 finds
/// its files so too.
fn find(dir: &Path, relative: &str) -> Option<PathBuf> {
    let exact = dir.join(relative);
    if exact.exists() {
        return Some(exact);
    }
    if cfg!(windows) {
        return None;
    }
    relative
        .split('/')
        .try_fold(dir.to_path_buf(), |dir, part| {
            fs::read_dir(dir)
                .ok()?
                .flatten()
                .find(|entry| entry.file_name().eq_ignore_ascii_case(part))
                .map(|entry| entry.path())
        })
}

/// Where OpenHD2 looks for a table, the highest place first.
fn places(game_dir: &Path) -> Vec<Place> {
    let Some(mods) = find(game_dir, MODS_DIR) else {
        return vec![Place::Loose];
    };
    let order = find(&mods, LOAD_ORDER_FILE)
        .and_then(|path| fs::read(path).ok())
        .map(|bytes| LoadOrder::parse(&decode_cp1252(&bytes)))
        .unwrap_or_default();
    let files = fs::read_dir(&mods)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().is_file())
        .map(|entry| entry.file_name().to_string_lossy().into_owned());
    order.places(files)
}

fn read_loose(game_dir: &Path) -> Result<Option<Vec<u8>>, String> {
    let Some(path) = find(game_dir, MAPS_TABLE_FILE) else {
        return Ok(None);
    };
    let mut content = Vec::new();
    File::open(path)
        .and_then(|file| {
            file.take(MAPS_TABLE_MAX as u64 + 1)
                .read_to_end(&mut content)
        })
        .map_err(|error| format!("{MAPS_TABLE_FILE} cannot be read: {error}"))?;
    if content.len() > MAPS_TABLE_MAX {
        return Err(format!(
            "{MAPS_TABLE_FILE} is larger than {MAPS_TABLE_MAX} bytes"
        ));
    }
    Ok(Some(content))
}

fn read_archived(game_dir: &Path, name: &str) -> Result<Option<Vec<u8>>, String> {
    let Some(path) = find(game_dir, MODS_DIR).map(|mods| mods.join(name)) else {
        return Ok(None);
    };
    File::open(path)
        .map_err(dta::DtaError::from)
        .and_then(|mut archive| dta::read_file(&mut archive, MAPS_TABLE_FILE, MAPS_TABLE_MAX))
        .map_err(|error| format!("{MODS_DIR}/{name} cannot be read: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hd2sm_core::model::Style;

    const LIST: &str = "<GAMESTYLE type=\"hd2multiplayer\"><MAP name=\"Alps3\" dir=\"a\"/><MAP name=\"Hanger\" dir=\"h\"/></GAMESTYLE>";
    /// Two files packed by OpenHD2's `dta_pack.py` (`--key blank --compression lz4hc`): a readme and a
    /// `maps.toml` with the new map "My Village", which takes Hanger out.
    const VILLAGE: &[u8] = include_bytes!("../tests/fixtures/village_mod.bin");

    /// OpenHD2's server: off Windows the only one there is.
    const OPENHD2: ExeKind = if cfg!(windows) {
        ExeKind::OpenHd2
    } else {
        ExeKind::SabreSquadron
    };

    fn put(dir: &Path, file: &str, content: impl AsRef<[u8]>) {
        let path = dir.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn names(maps: &ServerMaps) -> Vec<&str> {
        maps.catalog
            .maps(Style::Objectives)
            .iter()
            .map(|map| map.name.as_str())
            .collect()
    }

    #[test]
    fn a_mods_archive_adds_its_maps() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read(dir.path(), OPENHD2).is_none(), "no list, no maps");
        put(dir.path(), "Mods/Village.dta", VILLAGE);
        assert!(read(dir.path(), OPENHD2).is_none());
        put(dir.path(), "mpmaplist.txt", LIST);
        let maps = read(dir.path(), OPENHD2).unwrap();
        assert_eq!(names(&maps), ["Alps3", "My Village"]);
        assert_eq!(maps.tables, ["Village.dta"]);
        assert!(maps.problems.is_empty(), "{:?}", maps.problems);
        #[cfg(windows)]
        {
            let official = read(dir.path(), ExeKind::SabreSquadron).unwrap();
            assert_eq!(names(&official), ["Alps3", "Hanger"]);
            assert_eq!(official.listed_in(), "mpmaplist.txt");
        }

        // The one that comes with OpenHD2 says nothing.
        put(dir.path(), MAPS_TABLE_FILE, "# examples\n");
        assert_eq!(read(dir.path(), OPENHD2).unwrap().tables, ["Village.dta"]);
        // The game folder's goes before the mods', but for those that load_order.txt puts first.
        put(
            dir.path(),
            MAPS_TABLE_FILE,
            "[objectives.Hanger]\npresent = true",
        );
        let maps = read(dir.path(), OPENHD2).unwrap();
        assert_eq!(names(&maps), ["Alps3", "Hanger", "My Village"]);
        assert_eq!(maps.tables, ["the game folder", "Village.dta"]);
        put(dir.path(), "Mods/load_order.txt", "+village\r\n");
        let maps = read(dir.path(), OPENHD2).unwrap();
        assert_eq!(names(&maps), ["Alps3", "My Village"]);
        assert_eq!(maps.tables, ["Village.dta", "the game folder"]);
        put(dir.path(), "Mods/load_order.txt", "-village");
        let maps = read(dir.path(), OPENHD2).unwrap();
        assert_eq!(names(&maps), ["Alps3", "Hanger"]);
    }

    #[test]
    fn an_archive_that_cannot_be_read_is_said_and_the_rest_counts() {
        let dir = tempfile::tempdir().unwrap();
        put(dir.path(), "mpmaplist.txt", LIST);
        put(dir.path(), "Mods/Village.dta", VILLAGE);
        put(dir.path(), "Mods/Cut.dta", &VILLAGE[..VILLAGE.len() - 9]);
        put(dir.path(), "Mods/Page.dta", "<html>not found</html>");
        put(dir.path(), "Mods/mods.log", "of the server");
        let maps = read(dir.path(), OPENHD2).unwrap();
        assert_eq!(names(&maps), ["Alps3", "My Village"]);
        assert_eq!(
            maps.problems,
            [
                "Mods/Page.dta cannot be read: it is not a .dta archive",
                "Mods/Cut.dta cannot be read: it is packed with a key, or damaged",
            ]
        );
    }

    /// Off Windows too OpenHD2 finds its files whatever their case.
    #[test]
    fn names_are_found_in_any_case() {
        let dir = tempfile::tempdir().unwrap();
        put(dir.path(), "mpmaplist.txt", LIST);
        put(dir.path(), "MODS/village.DTA", VILLAGE);
        put(dir.path(), "MODS/Load_Order.txt", "other\n");
        put(
            dir.path(),
            "tables/openhd2/MAPS.TOML",
            "[objectives.Mill]\ndirectory = \"Mill\"",
        );
        let maps = read(dir.path(), OPENHD2).unwrap();
        assert_eq!(names(&maps), ["Alps3", "My Village", "Mill"]);
        assert_eq!(maps.tables, ["the game folder", "village.DTA"]);
    }
}
