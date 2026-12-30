//! Whether one request could mean two things: today, or before and after a change.
use crate::{
    Exposed, Exposures, Limit, Mounts, Unfit,
    text::{Pins, common, one_path, within},
};
use std::fmt;

/// Why two operations of one set cannot stand where they do. `known` says whether one
/// description holds both, so that callers see a fixed path beside a template.
pub(crate) fn dispute(one: &Side, other: &Side, known: bool) -> Option<String> {
    let (of_one, of_other) =
        common(&one.path, &other.path).filter(|_| one.method == other.method)?;
    let (a, b) = (one, other);
    if one_path(&one.path, &other.path) {
        return Some(format!(
            "{} {} is {} and {}",
            a.method, a.path, a.name, b.name
        ));
    }
    let fixed = |side: &Side| !side.path.contains('{');
    if known && (fixed(one) || fixed(other)) {
        return None; // OpenAPI matches the fixed path first, and callers do not send the other.
    }
    if one.excludes(&of_one) && other.excludes(&of_other) {
        return None;
    }
    let both = format!(
        "some requests fit {} at {} {} and {} at {}",
        a.name, a.method, a.path, b.name, b.path
    );
    let ask = |pins: &Pins| {
        pins.iter()
            .map(|(field, text)| format!("{{{field}}} is never {text:?}"))
            .collect::<Vec<_>>()
            .join(" or ")
    };
    Some(match (&*of_one, &*of_other) {
        ([], _) | (_, []) => {
            format!("{both}, and no exception can tell them apart. Move one of them")
        }
        _ => format!(
            "{both}. State for the first that {}, and for the second that {}. Such a request then reaches neither",
            ask(&of_one),
            ask(&of_other)
        ),
    })
}

/// One operation in a comparison.
pub(crate) struct Side<'a> {
    pub name: &'a str,
    pub method: &'a str,
    pub path: String,
    pub exposed: Option<&'a Exposed>,
}
impl Side<'_> {
    fn excludes(&self, pins: &Pins) -> bool {
        self.exposed
            .is_some_and(|it| pins.iter().any(|(field, text)| it.excludes(field, text)))
    }
}
impl<'a> Side<'a> {
    pub fn of(exposed: &'a Exposed, mount: &str) -> Self {
        let (name, method) = (exposed.operation(), exposed.method().as_str());
        Self {
            name,
            method,
            path: format!("{mount}{}", exposed.path()),
            exposed: Some(exposed),
        }
    }
}

/// One set of addresses, new or from existing bindings, as [`clashes`] takes it.
#[derive(Clone, Copy)]
pub enum Set<'a> {
    /// New addresses.
    Exposures(&'a Exposures),
    /// Those of existing bindings.
    Mounts(&'a Mounts),
}
impl<'a> From<&'a Exposures> for Set<'a> {
    fn from(set: &'a Exposures) -> Self {
        Self::Exposures(set)
    }
}
impl<'a> From<&'a Mounts> for Set<'a> {
    fn from(set: &'a Mounts) -> Self {
        Self::Mounts(set)
    }
}

/// The overlaps between several sets under one origin, each with what stands before its
/// paths, and with the methods and paths that are the host's own. A set has checked itself.
/// Sets of one kind can stand here as they are, and [`Set`] holds both kinds in one list.
///
/// This is stricter than within one set: callers of one description cannot see the paths of
/// another, so a fixed path beside another set's template is refused as well.
pub fn clashes<'a, S: Into<Set<'a>> + Copy>(
    sets: &[(&str, S)],
    own: &[(&str, &str)],
) -> Vec<Unfit> {
    let mut sides: Vec<(usize, Side<'_>)> = Vec::new();
    for (at, (mount, set)) in sets.iter().enumerate() {
        let routes = match (*set).into() {
            Set::Exposures(set) => set,
            Set::Mounts(set) => set.routes(),
        };
        sides.extend(routes.iter().map(|one| (at, Side::of(one, mount))));
    }
    for (at, (method, path)) in own.iter().enumerate() {
        let side = Side {
            name: "the host itself",
            method,
            path: path.to_string(),
            exposed: None,
        };
        sides.push((sets.len() + at, side));
    }
    let mut found = Vec::new();
    for (at, (set, one)) in sides.iter().enumerate() {
        let others = sides[..at].iter().filter(|(other, _)| other != set);
        let why = others.filter_map(|(_, other)| dispute(other, one, false));
        found.extend(why.map(|why| Unfit::all(Limit::Mapping, why)));
    }
    found
}

/// An operation at an address, as plain data that a host can keep.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Target {
    /// Such as `GET`.
    pub method: String,
    /// The whole path, with what the host puts before it.
    pub path: String,
    /// The host's mark for the application, as two of them can have operations with one key.
    pub owner: String,
    /// The operation's key.
    pub operation: String,
    /// Fields of the path with a text that each never holds here, from
    /// [`crate::Place::except`].
    pub except: Vec<(String, String)>,
    /// Whole paths that an existing source has beside this one. A request that fits one of
    /// them never reaches this operation.
    pub reserved: Vec<String>,
}

/// An address that callers may still use, and that now means something else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reassigned {
    /// Where the earlier operation stood.
    pub was: Target,
    /// What some or all requests for it reach now.
    pub now: Target,
}
impl fmt::Display for Reassigned {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { was, now } = self;
        write!(
            f,
            "{} {} was {}, and requests for it can now reach {} at {}",
            was.method,
            was.path,
            was.name(),
            now.name(),
            now.path
        )
    }
}

/// Every earlier address where a request can now reach another operation, by what a request
/// fits and not by equal text. `earlier` is everything the host ever advertised, not only
/// the last set: an address removed once and used again later is seen only then. `same` says
/// whether two targets, first the earlier one, mean one operation. That is usually so if
/// `owner` and `operation` are equal, and a host that renamed one knows better.
///
/// Not named: an operation that still stands where a new template only surrounds it, and two
/// that stood side by side before and still do. What to do is the host's decision.
pub fn reassigned(
    earlier: &[Target],
    later: &[Target],
    same: impl Fn(&Target, &Target) -> bool,
) -> Vec<Reassigned> {
    let mut found = Vec::new();
    for was in earlier {
        for now in later
            .iter()
            .filter(|now| now.method == was.method && !same(was, now))
        {
            let Some((of_was, of_now)) = common(&was.path, &now.path) else {
                continue;
            };
            let still = later.iter().any(|it| it.stands_for(was) && same(was, it));
            let stood = earlier.iter().any(|it| it.stands_for(now) && same(it, now));
            let settled = match (&*of_was, &*of_now) {
                // Each has requests of its own, so neither only surrounds the other.
                ([], []) if !one_path(&was.path, &now.path) => still && stood,
                ([], _) => still,
                (_, []) => stood,
                _ => still && stood,
            };
            let change = Reassigned {
                was: was.clone(),
                now: now.clone(),
            };
            if !settled
                && !of_now.iter().any(|pin| now.except.contains(pin))
                && !now.reserved.iter().any(|kept| within(&was.path, kept))
                && !found.contains(&change)
            {
                found.push(change);
            }
        }
    }
    found
}
impl Target {
    fn name(&self) -> String {
        match &*self.owner {
            "" => self.operation.clone(),
            owner => format!("{} of {owner}", self.operation),
        }
    }
    /// Whether both have one address, whatever its fields are called.
    fn stands_for(&self, other: &Self) -> bool {
        self.method == other.method && one_path(&self.path, &other.path)
    }
}
