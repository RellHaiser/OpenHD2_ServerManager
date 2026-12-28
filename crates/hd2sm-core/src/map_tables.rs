//! OpenHD2's changes of the map list: `Tables\OpenHD2\maps.toml`, of the game folder and of each mod
//! (`docs/02-plan.md` §8.6; the format is in OpenHD2's `docs/Data_Tables.md`).
//!
//! OpenHD2's server reads `mpmaplist.txt`, then these tables, the lowest mod's first, and a later one's
//! values count. They add maps, take maps out and change what a map allows. Only the first two matter for
//! a rotation, so this reads which maps there are and where, and leaves the rest of a table to the server:
//! what it finds wrong there it writes to [`ERRORS_LOG`].
//!
//! [`MapTable::parse`] reads one table, [`MapCatalog::change`] applies them all.

use toml::Spanned;
use toml::de::{DeTable, DeValue};

use crate::maplist::{CatalogMap, MapCatalog};
use crate::model::Style;

/// Where a table is, in the game folder and in a mod's archive.
pub const MAPS_TABLE_FILE: &str = "Tables/OpenHD2/maps.toml";
/// Where OpenHD2 writes what is wrong in its tables, anew at each start.
pub const ERRORS_LOG: &str = "Tables/OpenHD2/errors.log";
/// The largest table that OpenHD2 reads.
pub const MAPS_TABLE_MAX: usize = 16 * 1024 * 1024;

/// Changes for all maps, which add none.
const EVERY_MAP: &str = "every_map";
/// The longest name of a map or its folder.
const NAME_MAX: usize = 63;

/// The section of a style's maps.
const fn section(style: Style) -> &'static str {
    match style {
        Style::Deathmatch => "deathmatch",
        Style::Occupation => "occupation",
        Style::Objectives => "objectives",
        Style::Cooperative => "cooperative",
    }
}

/// What a table says of one map, as far as it matters here.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Change {
    style: Style,
    name: String,
    directory: Option<String>,
    present: Option<bool>,
    /// The table it is from ("Mods/MyMod.dta") and the line, for messages.
    file: String,
    line: usize,
}

impl Change {
    fn problem(&self, what: &str) -> String {
        format!(
            "{}, line {}: {}.{:?} {what}",
            self.file,
            self.line,
            section(self.style),
            self.name
        )
    }
}

/// One `maps.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MapTable {
    /// In the order of the lines.
    changes: Vec<Change>,
    problems: Vec<String>,
}

/// A name as OpenHD2 takes it: printable ASCII without quotes.
fn is_plain_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= NAME_MAX
        && name.bytes().all(|b| matches!(b, b' '..=b'~') && b != b'"')
}

impl MapTable {
    /// Reads a table; `file` names it in messages. A table that is not TOML has nothing the game uses,
    /// so it is empty but for the problem.
    pub fn parse(bytes: &[u8], file: &str) -> Self {
        let mut table = Self::default();
        let text = match std::str::from_utf8(bytes) {
            Ok(text) => text.strip_prefix('\u{feff}').unwrap_or(text),
            Err(error) => {
                let line = line_at(bytes, error.valid_up_to());
                table.problems.push(format!(
                    "{file}, line {line}: the text is not UTF-8 (nothing of the file is used)"
                ));
                return table;
            }
        };
        let root = match DeTable::parse(text) {
            Ok(root) => root,
            Err(error) => {
                let line = line_at(bytes, error.span().map_or(0, |span| span.start));
                table.problems.push(format!(
                    "{file}, line {line}: {} (nothing of the file is used)",
                    error.message()
                ));
                return table;
            }
        };
        for (key, value) in root.get_ref() {
            let name = key.get_ref().as_ref();
            let line = line_at(text.as_bytes(), key.span().start);
            let Some(style) = Style::ALL.into_iter().find(|s| section(*s) == name) else {
                if name != EVERY_MAP {
                    table
                        .problems
                        .push(format!("{file}, line {line}: {name} is not known"));
                }
                continue;
            };
            match value.get_ref() {
                DeValue::Table(maps) => table.read_section(style, maps, text, file),
                _ => table
                    .problems
                    .push(format!("{file}, line {line}: {name} is not a table")),
            }
        }
        table.changes.sort_by_key(|change| change.line);
        table
    }

    fn read_section(&mut self, style: Style, maps: &DeTable<'_>, text: &str, file: &str) {
        for (key, value) in maps {
            let mut change = Change {
                style,
                name: key.get_ref().to_string(),
                directory: None,
                present: None,
                file: file.to_owned(),
                line: line_at(text.as_bytes(), key.span().start),
            };
            if !is_plain_name(&change.name) {
                self.problems.push(change.problem(&format!(
                    "is not a map's name: up to {NAME_MAX} plain characters without quotes"
                )));
                continue;
            }
            let DeValue::Table(values) = value.get_ref() else {
                self.problems.push(change.problem("is not a table"));
                continue;
            };
            match values.get("directory").map(Spanned::get_ref) {
                Some(DeValue::String(directory)) if is_plain_name(directory) => {
                    change.directory = Some(directory.to_string());
                }
                Some(_) => {
                    self.problems.push(change.problem(
                        "has a \"directory\" that is not the name of a folder in Missions",
                    ))
                }
                None => {}
            }
            match values.get("present").map(Spanned::get_ref) {
                Some(DeValue::Boolean(present)) => change.present = Some(*present),
                Some(_) => self
                    .problems
                    .push(change.problem("has a \"present\" that is not true or false")),
                None => {}
            }
            self.changes.push(change);
        }
    }

    /// Whether it says anything of any map (the one that comes with OpenHD2 does not).
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty() && self.problems.is_empty()
    }
}

/// The line (from 1) of a byte.
fn line_at(text: &[u8], at: usize) -> usize {
    1 + text[..at.min(text.len())]
        .iter()
        .filter(|b| **b == b'\n')
        .count()
}

impl MapCatalog {
    /// Applies the tables, the lowest first, as OpenHD2's server does. Returns what is wrong in them, and
    /// which of their maps cannot be used in a rotation.
    pub fn change(&mut self, tables: Vec<MapTable>) -> Vec<String> {
        let mut problems = Vec::new();
        let mut changes: Vec<Change> = Vec::new();
        for table in tables {
            problems.extend(table.problems);
            for change in table.changes {
                let Some(at) = changes
                    .iter()
                    .position(|c| c.style == change.style && c.name == change.name)
                else {
                    changes.push(change);
                    continue;
                };
                // Two mods' new maps of the same name: the higher one's alone, at its place.
                let lower = &mut changes[at];
                let gone = lower.present == Some(false);
                if change.directory.is_some() && (lower.directory.is_some() || gone) {
                    if !gone && lower.directory != change.directory {
                        problems.push(
                            change
                                .problem(&format!("is used instead of the one in {}", lower.file)),
                        );
                    }
                    changes.remove(at);
                    changes.push(change);
                } else {
                    lower.directory = change.directory.or(lower.directory.take());
                    lower.present = change.present.or(lower.present);
                }
            }
        }

        // Which maps are out in the end: two tables can write a name in other letters, large and small.
        let mut out: Vec<(Style, String)> = Vec::new();
        for change in changes {
            let maps = self.maps_mut(change.style);
            let known = maps
                .iter_mut()
                .rev()
                .find(|map| map.name.eq_ignore_ascii_case(&change.name));
            match (known, &change.directory) {
                (Some(map), Some(directory)) => map.dir = Some(directory.clone()),
                (Some(_), None) => {}
                (None, Some(directory)) => {
                    let map = CatalogMap {
                        name: change.name.clone(),
                        dir: Some(directory.clone()),
                    };
                    if let Err(error) = map.map_name()
                        && change.present != Some(false)
                    {
                        problems.push(
                            change.problem(&format!("cannot be used in a rotation: {error}")),
                        );
                    }
                    maps.push(map);
                }
                (None, None) => {
                    // (One that takes out another mod's map, and that mod is not there, is right.)
                    if change.present != Some(false) {
                        problems.push(change.problem("is a new map and has no \"directory\""));
                    }
                    continue;
                }
            }
            let is_it = |(style, name): &(Style, String)| {
                *style == change.style && name.eq_ignore_ascii_case(&change.name)
            };
            match change.present {
                Some(false) => out.push((change.style, change.name.clone())),
                Some(true) => out.retain(|one| !is_it(one)),
                None => {}
            }
        }
        for (style, name) in out {
            self.maps_mut(style)
                .retain(|map| !map.name.eq_ignore_ascii_case(&name));
        }
        problems
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maplist::parse_mpmaplist;

    const LIST: &str = r#"<MAP_LIST>
  <GAMESTYLE type="deathmatch"><MAP name="Hill" dir="Hill_mp"/><MAP name="Harbour" dir="Harbour_mp"/></GAMESTYLE>
  <GAMESTYLE type="teamplay"><MAP name="Hill" dir="Hill_zone"/></GAMESTYLE>
</MAP_LIST>"#;

    /// The maps of a style as "Name (Folder)" after the tables, the lowest first, and what was wrong.
    fn changed(style: Style, tables: &[&str]) -> (Vec<String>, Vec<String>) {
        let mut catalog = parse_mpmaplist(LIST);
        let tables = tables
            .iter()
            .enumerate()
            .map(|(i, text)| MapTable::parse(text.as_bytes(), &format!("mod{}", i + 1)))
            .collect();
        let problems = catalog.change(tables);
        let maps = catalog
            .maps(style)
            .iter()
            .map(|m| format!("{} ({})", m.name, m.dir.as_deref().unwrap_or("none")))
            .collect();
        (maps, problems)
    }

    #[test]
    fn a_table_adds_changes_and_takes_out_maps() {
        let table = r#"
[deathmatch."My Map"]
directory = "MyMap_mp"
like = "Hill"
objectives = [{allied_text = 24991, axis_text = 24992, points = 5}]
[deathmatch."My Map".items]
600 = [1, 20]
[deathmatch.Fort]
directory = "Fort_mp"
[deathmatch.harbour]
present = false
[deathmatch.HILL]
directory = "Hill2_mp"
[occupation.Hill.items]
600 = 1
[every_map.items]
601 = 1
"#;
        let (maps, problems) = changed(Style::Deathmatch, &[table]);
        assert_eq!(
            maps,
            ["Hill (Hill2_mp)", "My Map (MyMap_mp)", "Fort (Fort_mp)"]
        );
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(changed(Style::Occupation, &[table]).0, ["Hill (Hill_zone)"]);
        assert!(changed(Style::Objectives, &[table]).0.is_empty());
        let (maps, problems) = changed(
            Style::Cooperative,
            &["[cooperative.New]\ndirectory = \"Co_New\""],
        );
        assert_eq!((maps, problems.len()), (vec!["New (Co_New)".to_owned()], 0));
    }

    #[test]
    fn a_higher_table_goes_before_a_lower_one() {
        let low = "[deathmatch.Fort]\ndirectory = \"A\"\npresent = false\n[deathmatch.Mill]\ndirectory = \"M\"\n[deathmatch.Hill]\npresent = false";
        // The other's Fort is a map of its own: what the lower one says of it does not count.
        let high = "[deathmatch.Fort]\ndirectory = \"B\"\n[deathmatch.Hill]\npresent = true";
        let (maps, problems) = changed(Style::Deathmatch, &[low, high]);
        assert_eq!(
            maps,
            [
                "Hill (Hill_mp)",
                "Harbour (Harbour_mp)",
                "Mill (M)",
                "Fort (B)"
            ]
        );
        assert!(problems.is_empty(), "{problems:?}");
        // Two new maps of the same name.
        let (maps, problems) = changed(
            Style::Deathmatch,
            &["[deathmatch.Fort]\ndirectory = \"A\"", high],
        );
        assert_eq!(maps[2], "Fort (B)");
        assert_eq!(
            problems,
            [r#"mod2, line 1: deathmatch."Fort" is used instead of the one in mod1"#]
        );
        // One that is changed and taken out by others.
        let (maps, _) = changed(
            Style::Deathmatch,
            &[
                "[deathmatch.Fort]\ndirectory = \"A\"",
                "[deathmatch.fort]\npresent = false\n[deathmatch.Gone]\npresent = false",
            ],
        );
        assert_eq!(maps, ["Hill (Hill_mp)", "Harbour (Harbour_mp)"]);
    }

    #[test]
    fn says_what_is_wrong_and_uses_the_rest() {
        let (maps, problems) = changed(
            Style::Deathmatch,
            &[
                "[deathmatch.One]\nlike = \"Hill\"\n[deathmatch.\"Caf\u{e9}\"]\ndirectory = \"C\"\n[deathmatch.Two]\ndirectory = 2\npresent = 1\n[deathmatch]\nThree = 3\n[coop.Four]\ndirectory = \"F\"\n[deathmatch.\"5th\"]\ndirectory = \"Fifth_mp\"",
            ],
        );
        assert_eq!(
            maps,
            ["Hill (Hill_mp)", "Harbour (Harbour_mp)", "5th (Fifth_mp)"]
        );
        let mut problems = problems;
        problems.sort();
        assert_eq!(
            problems,
            [
                "mod1, line 10: coop is not known",
                "mod1, line 12: deathmatch.\"5th\" cannot be used in a rotation: must not start with a digit or '-' (the server would read a number)",
                "mod1, line 1: deathmatch.\"One\" is a new map and has no \"directory\"",
                "mod1, line 3: deathmatch.\"Caf\u{e9}\" is not a map's name: up to 63 plain characters without quotes",
                "mod1, line 5: deathmatch.\"Two\" has a \"directory\" that is not the name of a folder in Missions",
                "mod1, line 5: deathmatch.\"Two\" has a \"present\" that is not true or false",
                "mod1, line 5: deathmatch.\"Two\" is a new map and has no \"directory\"",
                "mod1, line 9: deathmatch.\"Three\" is not a table",
            ]
        );
    }

    /// What the server does not read at all: hd2sm must not offer its maps.
    #[test]
    fn a_table_that_the_game_refuses_adds_nothing() {
        let good = "[deathmatch.Fort]\ndirectory = \"Fort_mp\"\n";
        for (wrong, line) in [
            ("presets = [\n", 3),
            ("directory = \"Twice\"", 3),
            ("[deathmatch]\nFort.present = false", 4),
        ] {
            let (maps, problems) = changed(Style::Deathmatch, &[&format!("{good}{wrong}")]);
            assert_eq!(maps.len(), 2, "{wrong}");
            assert_eq!(problems.len(), 1, "{wrong}");
            assert!(
                problems[0].starts_with(&format!("mod1, line {line}: ")),
                "{problems:?}"
            );
        }
        let list = "objectives = [\n  {points = 1}, # one\n  {points = 2,\n   side = \"axis\"},\n]\naircraft = {allied = 0, axis = 1,}\npresets = [\"a\",\n]";
        assert_eq!(
            changed(Style::Deathmatch, &[&format!("{good}{list}")]),
            (
                vec![
                    "Hill (Hill_mp)".to_owned(),
                    "Harbour (Harbour_mp)".to_owned(),
                    "Fort (Fort_mp)".to_owned()
                ],
                vec![]
            )
        );
        let table = MapTable::parse(b"[deathmatch]\n# \xE9", "mod1");
        assert_eq!(
            table.problems,
            ["mod1, line 2: the text is not UTF-8 (nothing of the file is used)"]
        );
    }

    #[test]
    fn the_table_that_comes_with_openhd2_changes_nothing() {
        assert!(MapTable::parse(b"\xEF\xBB\xBF# only comments\n", "x").is_empty());
        assert!(!MapTable::parse(b"[coop]", "x").is_empty());
    }
}
