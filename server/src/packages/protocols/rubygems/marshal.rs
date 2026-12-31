//! The parts of Ruby's Marshal 4.8 format that RubyGems indexes hold:
//! `[name, version, platform]` lists and gem specifications.

use std::collections::HashMap;

use super::gemspec::{Requirement, Specification};

/// Ruby's `Marshal.dump` of `[name, Gem::Version, platform]` tuples, the
/// body of `specs.4.8` and its `latest` and `prerelease` variants.
pub(super) fn tuples(tuples: &[(&str, &str, &str)]) -> Vec<u8> {
    let mut stream = Stream::default();
    stream.array(tuples.len());
    for (name, version, platform) in tuples {
        stream.array(3);
        stream.string(name);
        stream.version(version);
        stream.string(platform);
    }
    stream.bytes
}

/// Ruby's `Marshal.dump` of a specification, as `Gem::Specification#_dump`
/// writes it: the body of `quick/Marshal.4.8/{gem}.gemspec.rz` before it is
/// deflated. RubyGems loads it with `Gem::SafeMarshal`, which admits only the
/// classes, instance variables and symbols written here.
pub(super) fn specification(spec: &Specification) -> Vec<u8> {
    let mut fields = Stream::default();
    fields.array(19);
    fields.string(&spec.details.rubygems_version);
    fields.integer(spec.details.specification_version);
    fields.string(&spec.name);
    fields.version(&spec.version);
    // `Gem::Specification#date=` parses this form, which avoids a Time object.
    fields.string(&spec.details.date);
    fields.string(&spec.summary);
    fields.requirement(&spec.resolution.required_ruby_version);
    fields.requirement(&spec.resolution.required_rubygems_version);
    fields.string(&spec.resolution.platform);
    fields.array(spec.resolution.dependencies.len());
    for dependency in &spec.resolution.dependencies {
        fields.bytes.push(b'o');
        fields.symbol("Gem::Dependency");
        fields.length(4);
        fields.symbol("@name");
        fields.string(&dependency.name);
        fields.symbol("@requirement");
        fields.requirement(&dependency.requirement);
        fields.symbol("@type");
        fields.symbol(if dependency.development {
            "development"
        } else {
            "runtime"
        });
        fields.symbol("@prerelease");
        fields.bytes.push(b'F');
    }
    // The retired rubyforge_project field.
    fields.string("");
    fields.strings(&spec.details.email);
    fields.strings(&spec.details.authors);
    fields.string(&spec.description);
    match &spec.homepage {
        Some(homepage) => fields.string(homepage),
        None => fields.bytes.push(b'0'),
    }
    // The retired has_rdoc field.
    fields.bytes.push(b'T');
    // RubyGems 4 reads the platform from the field above. Older releases read
    // this one, and accept the same platform string here.
    fields.string(&spec.resolution.platform);
    fields.strings(&spec.details.licenses);
    fields.bytes.push(b'{');
    fields.length(spec.details.metadata.len());
    for (key, value) in &spec.details.metadata {
        fields.string(key);
        fields.string(value);
    }

    let mut stream = Stream::default();
    stream.bytes.push(b'u');
    stream.symbol("Gem::Specification");
    stream.length(fields.bytes.len());
    stream.bytes.extend_from_slice(&fields.bytes);
    stream.bytes
}

/// One Marshal stream: its bytes and the symbols it has defined, which later
/// uses refer to by index.
struct Stream {
    bytes: Vec<u8>,
    symbols: HashMap<&'static str, usize>,
}

impl Default for Stream {
    fn default() -> Self {
        Self {
            bytes: vec![4, 8],
            symbols: HashMap::new(),
        }
    }
}

impl Stream {
    /// Ruby's `w_long` for a non-negative value: one byte below 123, else a
    /// byte count followed by the value's little-endian bytes.
    fn length(&mut self, value: usize) {
        if value == 0 {
            self.bytes.push(0);
        } else if value < 123 {
            self.bytes.push(value as u8 + 5);
        } else {
            let bytes = value.to_le_bytes();
            let count = bytes.len() - value.leading_zeros() as usize / 8;
            self.bytes.push(count as u8);
            self.bytes.extend_from_slice(&bytes[..count]);
        }
    }

    fn integer(&mut self, value: u8) {
        self.bytes.push(b'i');
        self.length(value.into());
    }

    fn array(&mut self, length: usize) {
        self.bytes.push(b'[');
        self.length(length);
    }

    fn symbol(&mut self, name: &'static str) {
        if let Some(&index) = self.symbols.get(name) {
            self.bytes.push(b';');
            self.length(index);
            return;
        }
        self.symbols.insert(name, self.symbols.len());
        self.bytes.push(b':');
        self.length(name.len());
        self.bytes.extend_from_slice(name.as_bytes());
    }

    /// A UTF-8 string: its bytes and the `E` instance variable set to true.
    fn string(&mut self, value: &str) {
        self.bytes.extend_from_slice(b"I\"");
        self.length(value.len());
        self.bytes.extend_from_slice(value.as_bytes());
        self.length(1);
        self.symbol("E");
        self.bytes.push(b'T');
    }

    fn strings(&mut self, values: &[String]) {
        self.array(values.len());
        for value in values {
            self.string(value);
        }
    }

    /// `Gem::Version#marshal_dump`: the version string in a one-element array.
    fn version(&mut self, version: &str) {
        self.bytes.push(b'U');
        self.symbol("Gem::Version");
        self.array(1);
        self.string(version);
    }

    /// `Gem::Requirement#marshal_dump`: `[[operator, version], ...]` in a
    /// one-element array.
    fn requirement(&mut self, constraints: &Requirement) {
        self.bytes.push(b'U');
        self.symbol("Gem::Requirement");
        self.array(1);
        self.array(constraints.len());
        for (operator, version) in constraints {
            self.array(2);
            self.string(operator);
            self.version(version);
        }
    }
}
