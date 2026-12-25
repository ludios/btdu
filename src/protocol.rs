//! What a worker process sends to the process that started it.
//!
//! The other direction is simpler: each byte asks the worker to forget the subvolumes, because files
//! were deleted.
//!
//! A message starts with the number of its bytes, in 4 bytes. The rest is as in [`encoding`].
//!
//! [`encoding`]: crate::encoding

use std::io::{self, BufRead};

use crate::btrfs::{Failure, SubvolumePlace};
use crate::encoding::{Reader, Result, write_number, write_string};
use crate::samples::Offset;

#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    /// The first message.
    Start {
        /// How many bytes the samples are chosen from.
        total_size: u64,
    },
    /// Where a subvolume is. This comes before the first sample that refers to it, and after the
    /// same message about the subvolume that contains it.
    Subvolume {
        id: u64,
        /// None for the top level, for a deleted subvolume, and for a tree that isn't a subvolume.
        place: Option<SubvolumePlace>,
    },
    Sample(Sample),
    /// The worker has forgotten the subvolumes. What comes after this isn't about the time before the
    /// byte that asked for it. There is one such message for each byte.
    Forgot,
    /// The worker can't go on, and exits. This is the reason.
    Failed(String),
}

/// What is at a randomly chosen place.
#[derive(Clone, Debug, PartialEq)]
pub struct Sample {
    /// The flags of the chunk, or 0 if the place isn't in one.
    pub chunk_flags: u64,
    pub offset: Offset,
    /// The part of the [disk map](crate::disk_map) that the place is in.
    pub sector: usize,
    /// Whether nothing uses the place itself, so that `uses` are those of its whole extent.
    pub ignores_offset: bool,
    /// Who uses the data. A file is there as often as it uses it.
    pub uses: Vec<Use>,
    /// Why there may be more uses, or None if that worked.
    pub failure: Option<Failure>,
    /// How long it took to find this out, in units of 100 nanoseconds.
    pub duration: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Use {
    pub subvolume: u64,
    /// All paths of the file, relative to the root of the subvolume.
    pub paths: std::result::Result<Vec<Vec<u8>>, Failure>,
}

fn write_failure(out: &mut Vec<u8>, failure: &Failure) -> io::Result<()> {
    write_string(out, failure.what.as_bytes())?;
    write_number(out, u64::from(failure.errno.cast_unsigned()))?;
    write_string(out, &failure.path)
}

/// Reads a string of its own.
fn read_string(input: &mut Reader<impl BufRead>) -> Result<Vec<u8>> {
    let mut string = Vec::new();
    input.string(&mut string)?;
    Ok(string)
}

fn read_text(input: &mut Reader<impl BufRead>) -> Result<String> {
    String::from_utf8(read_string(input)?).map_err(|error| error.to_string())
}

fn read_failure(input: &mut Reader<impl BufRead>) -> Result<Failure> {
    Ok(Failure { what: read_text(input)?, errno: input.number()? as i32, path: read_string(input)? })
}

impl Message {
    /// Appends the message to `out`, without its length.
    fn write_content(&self, out: &mut Vec<u8>) -> io::Result<()> {
        match self {
            Message::Start { total_size } => {
                write_number(out, 0)?;
                write_number(out, *total_size)?;
            }
            Message::Subvolume { id, place } => {
                write_number(out, 1)?;
                write_number(out, *id)?;
                write_number(out, u64::from(place.is_some()))?;
                if let Some(SubvolumePlace { parent, path }) = place {
                    write_number(out, *parent)?;
                    write_string(out, path)?;
                }
            }
            Message::Sample(sample) => {
                let Offset { logical, device, physical } = sample.offset;
                write_number(out, 2)?;
                for number in [sample.chunk_flags, logical, device, physical, sample.sector as u64, sample.duration] {
                    write_number(out, number)?;
                }
                write_number(out, u64::from(sample.ignores_offset))?;
                write_number(out, sample.uses.len() as u64)?;
                for Use { subvolume, paths } in &sample.uses {
                    write_number(out, *subvolume)?;
                    write_number(out, u64::from(paths.is_ok()))?;
                    match paths {
                        Ok(paths) => {
                            write_number(out, paths.len() as u64)?;
                            for path in paths {
                                write_string(out, path)?;
                            }
                        }
                        Err(failure) => write_failure(out, failure)?,
                    }
                }
                write_number(out, u64::from(sample.failure.is_some()))?;
                if let Some(failure) = &sample.failure {
                    write_failure(out, failure)?;
                }
            }
            Message::Failed(reason) => {
                write_number(out, 3)?;
                write_string(out, reason.as_bytes())?;
            }
            Message::Forgot => write_number(out, 4)?,
        }
        Ok(())
    }

    /// The bytes to send.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = vec![0; 4];
        self.write_content(&mut out).expect("writing to memory works");
        let length = u32::try_from(out.len() - 4).expect("a message has less than 4 GiB");
        out[..4].copy_from_slice(&length.to_le_bytes());
        out
    }

    /// Takes a message out of the start of `input`. Returns None if there isn't a whole one yet.
    pub fn decode(input: &mut &[u8]) -> Result<Option<Message>> {
        let Some((length, rest)) = input.split_first_chunk() else {
            return Ok(None);
        };
        let Some((content, rest)) = rest.split_at_checked(u32::from_le_bytes(*length) as usize) else {
            return Ok(None);
        };
        *input = rest;

        let mut input = Reader::new(content);
        let message = match input.number()? {
            0 => Message::Start { total_size: input.number()? },
            1 => {
                let id = input.number()?;
                let mut place = None;
                if input.number()? != 0 {
                    place = Some(SubvolumePlace { parent: input.number()?, path: read_string(&mut input)? });
                }
                Message::Subvolume { id, place }
            }
            2 => {
                let chunk_flags = input.number()?;
                let offset = Offset { logical: input.number()?, device: input.number()?, physical: input.number()? };
                let sector = input.number()? as usize;
                let duration = input.number()?;
                let ignores_offset = input.number()? != 0;
                let mut uses = Vec::new();
                for _ in 0..input.number()? {
                    let subvolume = input.number()?;
                    let paths = if input.number()? != 0 {
                        Ok((0..input.number()?).map(|_| read_string(&mut input)).collect::<Result<_>>()?)
                    } else {
                        Err(read_failure(&mut input)?)
                    };
                    uses.push(Use { subvolume, paths });
                }
                let mut failure = None;
                if input.number()? != 0 {
                    failure = Some(read_failure(&mut input)?);
                }
                Message::Sample(Sample { chunk_flags, offset, sector, ignores_offset, uses, failure, duration })
            }
            3 => Message::Failed(read_text(&mut input)?),
            4 => Message::Forgot,
            kind => return Err(format!("the kind {kind} is unknown")),
        };
        if !input.is_at_end()? {
            return Err("there is something after its end".to_string());
        }
        Ok(Some(message))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_survive_the_way() {
        let failure = Failure { what: "open".to_string(), errno: 2, path: b"/mnt/\xff".to_vec() };
        let messages = [
            Message::Start { total_size: 1 << 40 },
            Message::Subvolume { id: 5, place: None },
            Message::Subvolume { id: 256, place: Some(SubvolumePlace { parent: 5, path: b"a/b".to_vec() }) },
            Message::Sample(Sample {
                chunk_flags: 1,
                offset: Offset { logical: 1 << 41, device: u64::MAX, physical: 0 },
                sector: 8191,
                ignores_offset: true,
                uses: vec![
                    Use { subvolume: 5, paths: Ok(vec![b"file".to_vec(), b"dir/link".to_vec()]) },
                    Use { subvolume: 256, paths: Err(failure.clone()) },
                    Use { subvolume: 5, paths: Ok(vec![]) },
                ],
                failure: Some(failure),
                duration: 1234,
            }),
            Message::Forgot,
            Message::Failed("it is broken".to_string()),
        ];
        let sent: Vec<_> = messages.iter().flat_map(Message::encode).collect();
        // They can arrive in pieces
        for length in 0..sent.len() {
            let mut input = &sent[..length];
            let mut received = Vec::new();
            while let Some(message) = Message::decode(&mut input).unwrap() {
                received.push(message);
            }
            assert_eq!(received, messages[..received.len()]);
            assert!(received.len() < messages.len());
        }
        let mut input = &sent[..];
        for message in messages {
            assert_eq!(Message::decode(&mut input), Ok(Some(message)));
        }
        assert_eq!(Message::decode(&mut input), Ok(None));
        assert_eq!(Message::decode(&mut &[1, 0, 0, 0, 9][..]), Err("the kind 9 is unknown".to_string()));
        assert_eq!(Message::decode(&mut &[1, 0, 0, 0, 0][..]), Err("it ends too early".to_string()));
        assert_eq!(Message::decode(&mut &[3, 0, 0, 0, 0, 1, 1][..]), Err("there is something after its end".to_string()));
    }
}
