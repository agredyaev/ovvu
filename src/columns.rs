//! Append/freeze variable-width column: N+1 offsets, one byte pool, no lengths.
#[derive(Debug)]
pub struct BytesColumn {
    offsets: Vec<u32>,
    bytes: Vec<u8>,
}
impl Default for BytesColumn {
    fn default() -> Self {
        Self {
            offsets: vec![0],
            bytes: Vec::new(),
        }
    }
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
        let end = self.offsets[len] as usize;
        self.offsets.truncate(len + 1);
        self.bytes.truncate(end);
    }

    pub(crate) fn byte_len(&self) -> usize {
        self.bytes.len()
    }
    pub fn len(&self) -> usize {
        self.offsets.len() - 1
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub(crate) fn empty_at(&self, index: usize) -> Option<bool> {
        Some(self.offsets.get(index)? == self.offsets.get(index.checked_add(1)?)?)
    }
    pub(crate) fn empty_rows(&self) -> impl Iterator<Item = bool> + '_ {
        self.offsets.windows(2).map(|w| w[0] == w[1])
    }
    pub fn get(&self, index: usize) -> Option<&[u8]> {
        let start = *self.offsets.get(index)? as usize;
        let end = *self.offsets.get(index.checked_add(1)?)? as usize;
        self.bytes.get(start..end)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn offsets_include_empty_values() {
        let mut c = BytesColumn::default();
        for v in [b"abc".as_slice(), b"", b"defg"] {
            c.push(v).unwrap();
        }
        assert_eq!(c.offsets, [0, 3, 3, 7]);
        assert_eq!(c.len(), 3);
        assert_eq!(c.get(0), Some(b"abc".as_slice()));
        assert_eq!(c.get(1), Some(b"".as_slice()));
        assert_eq!(c.get(2), Some(b"defg".as_slice()));
        assert_eq!(c.get(3), None);
        assert_eq!(c.get(usize::MAX), None);
    }
}
