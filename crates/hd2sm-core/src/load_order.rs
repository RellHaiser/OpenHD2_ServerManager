//! The order of the archives in OpenHD2's `Mods` folder, from its `load_order.txt` (`docs/02-plan.md` §8.6).
//!
//! One archive a line, the highest first; those it does not name come after them, by name. `-Name` turns an
//! archive off, `+Name` puts it before the loose files in the game folder, and `prefer_archives = yes` puts
//! all of them there. `#` starts a comment. Names compare without regard to case, `.dta` may be left out.

/// Beside the archives, in the game folder's `Mods`.
pub const MODS_DIR: &str = "Mods";
pub const LOAD_ORDER_FILE: &str = "load_order.txt";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoadOrder {
    /// The named archives, the highest first, and whether each goes before the loose files.
    named: Vec<(String, bool)>,
    disabled: Vec<String>,
    prefer_archives: bool,
}

/// Where a file of a mod or of the game folder is looked for, the highest place first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// An archive in the `Mods` folder.
    Archive(String),
    /// The game folder itself.
    Loose,
}

fn is_archive(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() >= 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".dta")
}

fn with_extension(name: &str) -> String {
    if is_archive(name) {
        name.to_owned()
    } else {
        format!("{name}.dta")
    }
}

impl LoadOrder {
    pub fn parse(text: &str) -> Self {
        let mut order = Self::default();
        for line in text.split('\n') {
            let line = line.split('#').next().unwrap_or("").trim_ascii();
            if line.is_empty() {
                continue;
            }
            // (Only this name is a setting: an archive's may have a '=' too.)
            if let Some((name, value)) = line.split_once('=')
                && name.trim_ascii().eq_ignore_ascii_case("prefer_archives")
            {
                match value.trim_ascii().to_ascii_lowercase().as_str() {
                    "yes" | "true" | "on" | "1" => order.prefer_archives = true,
                    "no" | "false" | "off" | "0" => order.prefer_archives = false,
                    _ => {}
                }
                continue;
            }
            if let Some(name) = line.strip_prefix('-') {
                if !name.trim_ascii().is_empty() {
                    order.disabled.push(with_extension(name.trim_ascii()));
                }
                continue;
            }
            let (name, first) = match line.strip_prefix('+') {
                Some(name) => (name.trim_ascii(), true),
                None => (line, false),
            };
            if name.is_empty() {
                continue;
            }
            let name = with_extension(name);
            match order
                .named
                .iter_mut()
                .find(|(known, _)| known.eq_ignore_ascii_case(&name))
            {
                Some((_, before)) => *before |= first,
                None => order.named.push((name, first)),
            }
        }
        order
    }

    /// The places in the order the game looks in them. `found`: the names of the files in the `Mods` folder.
    pub fn places(&self, found: impl IntoIterator<Item = String>) -> Vec<Place> {
        let mut found: Vec<String> = found
            .into_iter()
            .filter(|name| name.len() > 4 && is_archive(name))
            .filter(|name| !self.disabled.iter().any(|d| d.eq_ignore_ascii_case(name)))
            .collect();
        found.sort_by_key(|name| name.to_ascii_lowercase());
        let mut archives = Vec::new();
        for (name, first) in &self.named {
            if let Some(at) = found.iter().position(|f| f.eq_ignore_ascii_case(name)) {
                archives.push((found.remove(at), *first));
            }
        }
        archives.extend(found.into_iter().map(|name| (name, false)));
        let (before, after): (Vec<_>, Vec<_>) = archives
            .into_iter()
            .partition(|(_, first)| *first || self.prefer_archives);
        let archive = |(name, _)| Place::Archive(name);
        before
            .into_iter()
            .map(archive)
            .chain([Place::Loose])
            .chain(after.into_iter().map(archive))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The places as text, `*` for the game folder.
    fn places(order: &str, found: &[&str]) -> Vec<String> {
        LoadOrder::parse(order)
            .places(found.iter().map(|name| (*name).to_owned()))
            .into_iter()
            .map(|place| match place {
                Place::Archive(name) => name,
                Place::Loose => "*".to_owned(),
            })
            .collect()
    }

    #[test]
    fn without_a_file_by_name_after_the_loose_files() {
        assert_eq!(
            places("", &["b.dta", "C.DTA", "a.dta", "mods.log", ".dta"]),
            ["*", "a.dta", "b.dta", "C.DTA"]
        );
        assert_eq!(places("", &[]), ["*"]);
    }

    #[test]
    fn the_named_come_first_as_the_game_reads_them() {
        let order = "# mine\r\nzeta          # the highest\r\n-Off\r\n\r\nGONE.dta\r\n+pics.DTA\r\nZeta.dta\r\n";
        assert_eq!(
            places(order, &["alpha.dta", "off.dta", "Pics.dta", "Zeta.dta"]),
            ["Pics.dta", "*", "Zeta.dta", "alpha.dta"]
        );
        // A later '+' counts for an archive named before, and '-' wherever it stands.
        assert_eq!(
            places("a\n+A.dta\nb\n-b", &["a.dta", "b.dta"]),
            ["a.dta", "*"]
        );
    }

    #[test]
    fn all_archives_can_go_before_the_loose_files() {
        let found = ["a.dta", "b=c.dta"];
        assert_eq!(
            places("Prefer_Archives = Yes\nb=c", &found),
            ["b=c.dta", "a.dta", "*"]
        );
        assert_eq!(
            places("prefer_archives=yes\nprefer_archives = off", &found),
            ["*", "a.dta", "b=c.dta"]
        );
        assert_eq!(places("prefer_archives = maybe", &found)[0], "*");
    }
}
