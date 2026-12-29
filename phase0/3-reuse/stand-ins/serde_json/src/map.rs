use crate::Value;

/// Fields in the order in which they came. A look-up reads them one by one, which is enough for this experiment.
#[derive(Clone, Debug, Default)]
pub struct Map<K, V> {
    fields: Vec<(K, V)>,
}

/// As in `serde_json` with `preserve_order`, the order says nothing about whether two maps are equal.
impl PartialEq for Map<String, Value> {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter().all(|(name, value)| other.get(name) == Some(value))
    }
}

pub enum Entry<'a> {
    Occupied(&'a mut Value),
    Vacant(&'a mut Map<String, Value>, String),
}

impl<'a> Entry<'a> {
    pub fn or_insert(self, value: Value) -> &'a mut Value {
        match self {
            Entry::Occupied(found) => found,
            Entry::Vacant(map, name) => {
                map.fields.push((name, value));
                &mut map.fields.last_mut().unwrap().1
            }
        }
    }
}

impl Map<String, Value> {
    pub fn new() -> Self {
        Map { fields: Vec::new() }
    }

    fn place(&self, name: &str) -> Option<usize> {
        self.fields.iter().position(|(own, _)| own == name)
    }

    pub fn insert(&mut self, name: String, value: Value) -> Option<Value> {
        match self.place(&name) {
            Some(at) => Some(std::mem::replace(&mut self.fields[at].1, value)),
            None => {
                self.fields.push((name, value));
                None
            }
        }
    }

    pub fn get(&self, name: &str) -> Option<&Value> {
        self.place(name).map(|at| &self.fields[at].1)
    }

    pub fn get_mut(&mut self, name: &str) -> Option<&mut Value> {
        match self.place(name) {
            Some(at) => Some(&mut self.fields[at].1),
            None => None,
        }
    }

    pub fn contains_key(&self, name: &str) -> bool {
        self.place(name).is_some()
    }

    pub fn entry(&mut self, name: impl Into<String>) -> Entry<'_> {
        let name = name.into();
        match self.place(&name) {
            Some(at) => Entry::Occupied(&mut self.fields[at].1),
            None => Entry::Vacant(self, name),
        }
    }

    pub fn len(&self) -> usize {
        self.fields.len()
    }

    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &Value)> {
        self.fields.iter().map(|(name, value)| (name, value))
    }
}
