//! Append/freeze variable-width column: N end offsets (implicit initial zero), one byte pool, no lengths.
#[derive(Debug, Default)]
pub struct BytesColumn {
    offsets: Vec<u32>,
    bytes: Vec<u8>,
}
impl BytesColumn {
    pub fn push(&mut self, value: &[u8]) -> Result<(), &'static str> {
        self.reserve(value.len())?;
        self.push_reserved(value);
        Ok(())
    }

    // Reserve all participating columns before committing any logical rows.
    pub(crate) fn reserve(&mut self, len: usize) -> Result<(), &'static str> {
        let end = self.bytes.len().checked_add(len).ok_or("column overflow")?;
        u32::try_from(end).map_err(|_| "column exceeds u32 offsets")?;
        self.bytes
            .try_reserve(len)
            .map_err(|_| "allocation failed")?;
        self.offsets
            .try_reserve(1)
            .map_err(|_| "allocation failed")?;
        Ok(())
    }

    pub(crate) fn push_reserved(&mut self, value: &[u8]) {
        let end = u32::try_from(self.bytes.len() + value.len()).expect("reserved column range");
        self.bytes.extend_from_slice(value);
        self.offsets.push(end);
    }

    pub(crate) fn truncate(&mut self, len: usize) {
        assert!(len <= self.len());
        let end = len.checked_sub(1).map_or(0, |i| self.offsets[i]) as usize;
        self.offsets.truncate(len);
        self.bytes.truncate(end);
    }

    pub(crate) fn byte_len(&self) -> usize {
        self.bytes.len()
    }
    pub fn len(&self) -> usize {
        self.offsets.len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub(crate) fn empty_at(&self, index: usize) -> Option<bool> {
        Some(*self.offsets.get(index)? == self.start(index))
    }
    pub(crate) fn empty_rows(&self) -> impl Iterator<Item = bool> + '_ {
        let mut start = 0;
        self.offsets.iter().map(move |&end| {
            let empty = start == end;
            start = end;
            empty
        })
    }
    pub(crate) fn rows(&self) -> impl Iterator<Item = &[u8]> + '_ {
        let mut start = 0;
        self.offsets.iter().map(move |&end| {
            let end = end as usize;
            let value = &self.bytes[start..end];
            start = end;
            value
        })
    }
    fn start(&self, index: usize) -> u32 {
        index.checked_sub(1).map_or(0, |i| self.offsets[i])
    }
    pub fn get(&self, index: usize) -> Option<&[u8]> {
        let end = *self.offsets.get(index)? as usize;
        let start = self.start(index) as usize;
        self.bytes.get(start..end)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn empty_columns_are_lazy_and_truncate_preserves_alignment() {
        let mut c = BytesColumn::default();
        assert_eq!((c.offsets.capacity(), c.bytes.capacity()), (0, 0));
        for v in [b"".as_slice(), b"x", b"", b"yz", b""] {
            c.push(v).unwrap();
        }
        assert_eq!(
            c.empty_rows().collect::<Vec<_>>(),
            [true, false, true, false, true]
        );
        assert_eq!(c.empty_at(usize::MAX), None);
        for n in (0..5).rev() {
            c.truncate(n);
            assert_eq!(c.len(), n);
            assert_eq!(c.get(n), None);
            assert_eq!(c.empty_at(n), None);
            assert_eq!(c.empty_rows().count(), n);
        }
        assert!(c.bytes.is_empty());
        c.push(b"again").unwrap();
        assert_eq!(c.get(0), Some(b"again".as_slice()));
    }

    #[test]
    fn offsets_include_empty_values() {
        let mut c = BytesColumn::default();
        for v in [b"abc".as_slice(), b"", b"defg"] {
            c.push(v).unwrap();
        }
        assert_eq!(c.offsets, [3, 3, 7]);
        assert_eq!(c.len(), 3);
        assert_eq!(c.get(0), Some(b"abc".as_slice()));
        assert_eq!(c.get(1), Some(b"".as_slice()));
        assert_eq!(c.get(2), Some(b"defg".as_slice()));
        assert_eq!(c.get(3), None);
        assert_eq!(c.get(usize::MAX), None);
    }
}
