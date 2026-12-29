use super::{Input, Result, Rows};

/// Rows of one leaf page in their stored form: key, length of the value, value.
///
/// Lookups search this form. A cached page with an allocation for every key and
/// value would take several times the memory of the stored one, so that fewer pages
/// stay and the next lookup decodes them again.
#[derive(Debug)]
pub(crate) struct Leaf {
    bytes: Box<[u8]>,
    key_bytes: usize,
    count: usize,
    /// Where each row starts and the last one ends, unless all rows are equally long.
    bounds: Option<Box<[u32]>>,
}

impl Leaf {
    pub(super) fn decode(
        bytes: Box<[u8]>,
        count: usize,
        key_bytes: usize,
        path: &str,
    ) -> Result<Self> {
        let mut input = Input::new(&bytes, path);
        let mut bounds = vec![0];
        for _ in 0..count {
            input.take(key_bytes)?;
            let length = input.u32()? as usize;
            input.take(length)?;
            bounds.push((bytes.len() - input.remaining()) as u32);
        }
        input.finish()?;
        let mut lengths = bounds.windows(2).map(|row| row[1] - row[0]);
        let first = lengths.next();
        let is_even = lengths.all(|length| Some(length) == first);
        Ok(Self {
            key_bytes,
            count,
            bounds: (!is_even).then(|| bounds.into()),
            bytes,
        })
    }

    fn bound(&self, index: usize) -> usize {
        match &self.bounds {
            Some(bounds) => bounds[index] as usize,
            None => self.bytes.len() / self.count * index,
        }
    }

    pub(super) fn row(&self, index: usize) -> (&[u8], &[u8]) {
        let row = &self.bytes[self.bound(index)..self.bound(index + 1)];
        let (key, value) = row.split_at(self.key_bytes);
        (key, &value[size_of::<u32>()..])
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&[u8], &[u8])> {
        (0..self.count).map(|index| self.row(index))
    }

    pub(crate) fn to_rows(&self) -> Rows {
        let rows = self.iter().map(|(key, value)| (key.into(), value.into()));
        rows.collect()
    }

    /// Return the value of `key`.
    pub(crate) fn find(&self, key: &[u8]) -> Option<&[u8]> {
        let (mut start, mut end) = (0, self.count);
        while start < end {
            let middle = start + (end - start) / 2;
            let (found, value) = self.row(middle);
            match found.cmp(key) {
                std::cmp::Ordering::Less => start = middle + 1,
                std::cmp::Ordering::Equal => return Some(value),
                std::cmp::Ordering::Greater => end = middle,
            }
        }
        None
    }

    #[cfg(feature = "storage")]
    pub(super) fn resident_bytes(&self) -> usize {
        let bounds = self.bounds.as_ref().map_or(0, |bounds| bounds.len());
        self.bytes.len() + bounds * size_of::<u32>()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leaf(values: &[&[u8]]) -> Leaf {
        let mut bytes = Vec::new();
        for (index, value) in values.iter().enumerate() {
            bytes.push(2 * index as u8 + 1);
            bytes.extend((value.len() as u32).to_le_bytes());
            bytes.extend(*value);
        }
        Leaf::decode(bytes.into(), values.len(), 1, "leaf").unwrap()
    }

    #[test]
    fn a_leaf_finds_the_value_of_each_key_and_of_no_other() {
        let cases: [&[&[u8]]; 4] = [
            &[b"even", b"rows", b"only"],
            &[b"", b"longer", b"x"],
            &[b"one"],
            &[b"", b""],
        ];
        for values in cases {
            let leaf = leaf(values);
            let found = (0..=2 * values.len() as u8).map(|key| leaf.find(&[key]));
            let expected = values.iter().flat_map(|value| [None, Some(*value)]);
            assert!(found.eq(expected.chain([None])));
        }
    }

    #[test]
    fn rows_of_one_length_need_no_bounds() {
        let cases: [(&[&[u8]], bool); 2] =
            [(&[b"even", b"rows"], false), (&[b"odd", b"rows"], true)];
        for (values, has_bounds) in cases {
            assert_eq!(leaf(values).bounds.is_some(), has_bounds);
        }
    }
}
