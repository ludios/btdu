//! Numbers and strings as bytes.
//!
//! A number takes 1 to 10 bytes, which have 7 bits each, the lowest first. The highest bit of each
//! byte says whether another one follows. A string is the number of its bytes, and then these.

use std::io::{self, BufRead, Write};

/// The error says what is wrong with the input.
pub type Result<T> = std::result::Result<T, String>;

/// Reads what the functions below wrote.
pub struct Reader<R> {
    input: R,
}

impl<R: BufRead> Reader<R> {
    pub fn new(input: R) -> Reader<R> {
        Reader { input }
    }

    /// The next bytes: at least one, and as many as are available without waiting.
    fn buffer(&mut self) -> Result<&[u8]> {
        let buffer = self.input.fill_buf().map_err(|error| error.to_string())?;
        if buffer.is_empty() {
            return Err("it ends too early".to_string());
        }
        Ok(buffer)
    }

    /// Reads `count` bytes, and appends them to `out`.
    fn bytes(&mut self, mut count: u64, out: &mut Vec<u8>) -> Result<()> {
        while count > 0 {
            let buffer = self.buffer()?;
            let length = count.min(buffer.len() as u64) as usize;
            out.extend(&buffer[..length]);
            self.input.consume(length);
            count -= length as u64;
        }
        Ok(())
    }

    pub fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut bytes = Vec::new();
        self.bytes(N as u64, &mut bytes)?;
        Ok(bytes.try_into().expect("there are N bytes"))
    }

    pub fn number(&mut self) -> Result<u64> {
        let mut result = 0;
        for shift in (0..64).step_by(7) {
            let byte = self.buffer()?[0];
            self.input.consume(1);
            // The last byte has only one bit
            if shift == 63 && byte > 1 {
                break;
            }
            result |= u64::from(byte & 0x7f) << shift;
            if byte < 0x80 {
                return Ok(result);
            }
        }
        Err("a number is too large".to_string())
    }

    /// Reads a string, and appends it to `out`.
    pub fn string(&mut self, out: &mut Vec<u8>) -> Result<()> {
        let length = self.number()?;
        self.bytes(length, out)
    }

    /// Whether everything was read.
    pub fn is_at_end(&mut self) -> Result<bool> {
        Ok(self.input.fill_buf().map_err(|error| error.to_string())?.is_empty())
    }
}

pub fn write_number(out: &mut impl Write, mut number: u64) -> io::Result<()> {
    while number >= 0x80 {
        out.write_all(&[number as u8 | 0x80])?;
        number >>= 7;
    }
    out.write_all(&[number as u8])
}

pub fn write_string(out: &mut impl Write, string: &[u8]) -> io::Result<()> {
    write_number(out, string.len() as u64)?;
    out.write_all(string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_use_as_few_bytes_as_they_need() {
        for (number, length) in [(0, 1), (127, 1), (128, 2), (1 << 14, 3), (1 << 62, 9), (u64::MAX, 10)] {
            let mut bytes = Vec::new();
            write_number(&mut bytes, number).unwrap();
            assert_eq!(bytes.len(), length);
            assert_eq!(Reader::new(&bytes[..]).number(), Ok(number));
        }
        // 2^64
        let too_large = [&[0x80; 9][..], &[2]].concat();
        assert_eq!(Reader::new(&too_large[..]).number(), Err("a number is too large".to_string()));
    }

    #[test]
    fn strings_know_their_length() {
        let mut bytes = Vec::new();
        write_string(&mut bytes, b"a\0b").unwrap();
        write_string(&mut bytes, b"").unwrap();
        assert_eq!(bytes, b"\x03a\0b\0");
        let mut reader = Reader::new(&bytes[..]);
        let mut string = Vec::new();
        reader.string(&mut string).unwrap();
        assert!(!reader.is_at_end().unwrap());
        reader.string(&mut string).unwrap();
        assert!(reader.is_at_end().unwrap());
        assert_eq!(string, b"a\0b");
        assert_eq!(Reader::new(&bytes[..3]).string(&mut string), Err("it ends too early".to_string()));
    }
}
