//! What pull would write now for an entry it cannot judge, as one hash in
//! `details.fingerprint`. A host that keeps a person's review of the entry can then tell
//! when the publisher's side changed, whatever the report's own words are.
use super::*;
use sha2::{Digest, Sha256};
use std::collections::VecDeque;

/// The hash of one offered schema without the names it refers to, and where those lead.
pub(super) type Shape = ([u8; 32], Vec<String>);

impl Pull<'_> {
    pub(super) fn fingerprint_binding(&self, entry: &mut Row, key: &str) -> Result<(), Error> {
        let Some(index) = self.round.offers.get(key) else {
            return Ok(());
        };
        let slots = ["input", "output"].map(|slot| format!("/operations/u{index}/{slot}"));
        self.fingerprint(entry, slots.into())
    }

    /// Hash the offers at `pending` and every schema they reach, each once and in the order
    /// reached. The names pull gives schemas depend on the held document, and are left out.
    pub(super) fn fingerprint(
        &self,
        entry: &mut Row,
        mut pending: VecDeque<String>,
    ) -> Result<(), Error> {
        if entry.get("status") != Some(&J::str("unassessed")) {
            return Ok(());
        }
        let mut hash = Sha256::new();
        let mut places = BTreeMap::new();
        while let Some(at) = pending.pop_front() {
            check(self.control)?;
            if !self.round.shapes.borrow().contains_key(&at) {
                let shape = self.shape(&at)?;
                self.round.shapes.borrow_mut().insert(at.clone(), shape);
            }
            let shapes = self.round.shapes.borrow();
            let (schema, references) = &shapes[&at];
            hash.update(schema);
            for next in references {
                let place = places.len() as u64;
                let place = places.entry(next.clone()).or_insert_with(|| {
                    pending.push_back(next.clone());
                    place
                });
                hash.update(place.to_be_bytes());
            }
        }
        if let Some(J::Obj(details)) = entry.get_mut("details") {
            let hash = format!("sha256:{:x}", hash.finalize());
            details.push(("fingerprint".into(), J::Str(hash)));
        }
        Ok(())
    }

    fn shape(&self, at: &str) -> Result<Shape, Error> {
        let Some(schema) = self.offered.at(at) else {
            return Ok(Shape::default());
        };
        // Members in one order, except in a schema nested too deep for this parser.
        let sorted = match serde_json_compat::from_str::<serde_json_compat::Value>(schema.text()) {
            Ok(mut value) => {
                value.sort_all_objects();
                value.to_string()
            }
            Err(_) => schema.text().to_owned(),
        };
        let sorted = through::parsed(sorted)?;
        let (mut references, mut blank) = (Vec::new(), BTreeMap::new());
        renames::walk_refs(std::iter::once(sorted.view()), self.control, |_, name| {
            let token = crate::request::pointer_token(&name);
            references.push(format!("/schemas/{token}"));
            blank.insert(name.into_owned(), String::from("0"));
        })?;
        let budget = Cell::new(self.options.result_bytes);
        let blanked = renames::named(sorted.view(), &blank, &budget, self.control)?;
        let text = blanked.as_ref().unwrap_or(&sorted).text();
        Ok((Sha256::digest(text).into(), references))
    }
}
