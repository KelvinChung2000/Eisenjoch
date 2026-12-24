use indexmap::IndexMap;
use rustc_hash::FxHashMap;

use super::{Feature, Setting, SettingKind};

/// The settings of a site, from the features whose name starts with `prefix` and a dot.
///
/// A feature wider than one bit becomes a [`SettingKind::Word`]. Features `GROUP.OPTION` of which
/// every two disagree on a bit become the options of `GROUP`. Any other feature becomes a setting
/// with the options `ON` and `OFF`.
pub fn site_settings(prefix: &str, features: &[Feature]) -> Vec<Setting> {
    let own: IndexMap<&str, &Feature> = features
        .iter()
        .filter_map(|feature| {
            let name = feature.name.strip_prefix(prefix)?.strip_prefix('.')?;
            Some((name, feature))
        })
        .collect();
    let mut groups: FxHashMap<&str, Vec<(&str, &Feature)>> = FxHashMap::default();
    for (&name, &feature) in &own {
        if let Some((group, option)) = name.rsplit_once('.') {
            if feature.width == 1 && !own.contains_key(group) {
                groups.entry(group).or_default().push((option, feature));
            }
        }
    }
    groups.retain(|_, options| options.len() > 1 && exclude_each_other(options));

    let mut values: IndexMap<&str, SettingKind> = IndexMap::new();
    for (&name, &feature) in &own {
        let group = name.rsplit_once('.').map(|(group, _)| group);
        if feature.width > 1 {
            values.insert(name, SettingKind::Word(feature.name.clone()));
        } else if let Some((group, options)) = group.and_then(|group| groups.get_key_value(group)) {
            let options = options
                .iter()
                .map(|(option, feature)| ((*option).to_owned(), vec![feature.name.clone()]))
                .collect();
            values.insert(group, SettingKind::Options(options));
        } else {
            let on = ("ON".to_owned(), vec![feature.name.clone()]);
            values.insert(
                name,
                SettingKind::Options(vec![on, ("OFF".to_owned(), vec![])]),
            );
        }
    }
    values
        .into_iter()
        .map(|(name, value)| Setting {
            name: name.to_owned(),
            value,
        })
        .collect()
}

fn exclude_each_other(options: &[(&str, &Feature)]) -> bool {
    options.iter().enumerate().all(|(index, (_, one))| {
        options[index + 1..]
            .iter()
            .all(|(_, other)| disagree(one, other))
    })
}

fn disagree(one: &Feature, other: &Feature) -> bool {
    one.bits.iter().any(|bit| {
        other
            .bits
            .iter()
            .any(|other| other.number == bit.number && other.value != bit.value)
    })
}
