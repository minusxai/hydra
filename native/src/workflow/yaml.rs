// Decode directly into ordered JSON. YAML aliases are materialized by the parser,
// so charge repeated values as they are read, before allocating an expanded tree.
// Mapping keys stay strings, including env names such as TRUE and NULL.
use super::*;
use serde::de::{DeserializeSeed, Deserializer, Error, MapAccess, SeqAccess, Visitor};

struct Budget(u64);
impl Budget {
    fn charge<E: Error>(&mut self, n: usize) -> std::result::Result<(), E> {
        let (ok, next) = scheduler::distributed::yaml_budget_charge(self.0, n as u64);
        if !ok {
            return Err(E::custom("Excessive YAML expansion"));
        }
        self.0 = next;
        Ok(())
    }
}

impl<'de> DeserializeSeed<'de> for &mut Budget {
    type Value = V;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> std::result::Result<V, D::Error> {
        self.charge(16)?;
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for &mut Budget {
    type Value = V;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a workflow value")
    }
    fn visit_unit<E: Error>(self) -> Result<V, E> {
        Ok(V::Null)
    }
    fn visit_bool<E: Error>(self, b: bool) -> Result<V, E> {
        Ok(V::Bool(b))
    }
    fn visit_i64<E: Error>(self, n: i64) -> Result<V, E> {
        self.visit_f64(n as f64)
    }
    fn visit_u64<E: Error>(self, n: u64) -> Result<V, E> {
        self.visit_f64(n as f64)
    }
    fn visit_f64<E: Error>(self, n: f64) -> Result<V, E> {
        if !n.is_finite() {
            return Err(E::custom("Expected a finite number"));
        }
        Ok(json!(n))
    }
    fn visit_str<E: Error>(self, s: &str) -> Result<V, E> {
        self.charge(s.len())?;
        Ok(V::String(s.to_owned()))
    }
    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<V, S::Error> {
        let mut out = vec![];
        while let Some(item) = seq.next_element_seed(&mut *self)? {
            out.push(item);
        }
        Ok(V::Array(out))
    }
    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<V, M::Error> {
        let mut out = Obj::new();
        while let Some(key) = map.next_key::<String>()? {
            self.charge(key.len())?;
            if out.contains_key(&key) {
                return Err(M::Error::custom("Duplicate workflow key"));
            }
            out.insert(key, map.next_value_seed(&mut *self)?);
        }
        Ok(V::Object(out))
    }
}

struct Document(V);

impl<'de> serde::Deserialize<'de> for Document {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        (&mut Budget(100 * 65536)).deserialize(d).map(Self)
    }
}

pub(super) fn decode(source: &str) -> Result<V> {
    serde_saphyr::from_str::<Document>(source)
        .map(|doc| doc.0)
        .map_err(|e| match e.location() {
            Some(loc) => anyhow!(
                "Invalid workflow YAML at line {}, column {}",
                loc.line(),
                loc.column()
            ),
            None => anyhow!("Invalid workflow YAML"),
        })
}
