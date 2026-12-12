use std::borrow::Cow;

type Text = Cow<'static, str>;

/// Fields an application supplies, one per entry, in message order.
///
/// Names are lowercase; [`crate::middleware::Lint`] checks the rules NSGI states for them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Headers(Vec<(Text, Text)>);

impl Headers {
    /// The value of the first field named `name`.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.get_all(name).next()
    }

    /// The values of every field named `name`, in order.
    pub fn get_all<'a, 'n>(&'a self, name: &'n str) -> impl Iterator<Item = &'a str> + use<'a, 'n> {
        self.iter()
            .filter(move |(key, _)| *key == name)
            .map(|(_, value)| value)
    }

    /// Replaces the first field named `name`, removing the others, or appends one if none is.
    pub fn set(&mut self, name: impl Into<Text>, value: impl Into<Text>) {
        let (name, value) = (name.into(), value.into());
        match self.0.iter().position(|(key, _)| *key == name) {
            Some(index) => {
                self.0[index].1 = value;
                let mut position = 0;
                self.0.retain(|(key, _)| {
                    position += 1;
                    position <= index + 1 || *key != name
                });
            }
            None => self.0.push((name, value)),
        }
    }

    /// Appends a field.
    pub fn add(&mut self, name: impl Into<Text>, value: impl Into<Text>) -> &mut Self {
        self.0.push((name.into(), value.into()));
        self
    }

    /// Removes every field named `name`.
    pub fn remove(&mut self, name: &str) {
        self.retain(|key, _| key != name);
    }

    /// Keeps only the fields for which `f` returns true.
    pub fn retain(&mut self, mut f: impl FnMut(&str, &str) -> bool) {
        self.0.retain(|(name, value)| f(name, value));
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.iter().map(|(name, value)| (&**name, &**value))
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl<N: Into<Text>, V: Into<Text>> FromIterator<(N, V)> for Headers {
    fn from_iter<I: IntoIterator<Item = (N, V)>>(fields: I) -> Self {
        Headers(
            fields
                .into_iter()
                .map(|(name, value)| (name.into(), value.into()))
                .collect(),
        )
    }
}
