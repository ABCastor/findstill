// Gemma applies added tokens before replacing spaces. The split pattern is
// then absent, so each remaining span is one BPE word.
use crate::{install, model::REV};
use anyhow::{Context, Result, ensure};
use memmap2::Mmap;
use serde::Deserialize;
use std::{collections::HashMap, fs::File, path::Path};

const MAGIC: &[u8; 8] = b"FSBPE001";
const HEADER: usize = 64;
const EMPTY: u32 = u32::MAX;

#[derive(Deserialize)]
struct Source {
    added_tokens: Vec<Added>,
    model: Bpe,
}
#[derive(Deserialize)]
struct Added {
    content: String,
    id: u32,
}
#[derive(Deserialize)]
struct Bpe {
    vocab: HashMap<String, u32>,
    merges: Vec<[String; 2]>,
}

fn bucket(key: u64, size: usize) -> usize {
    let n = (key ^ (key >> 31)).wrapping_mul(0x9e3779b97f4a7c15);
    (n >> (64 - size.trailing_zeros())) as usize
}

fn compile(source: &Path, path: &Path) -> Result<()> {
    let input: Source = serde_json::from_slice(&std::fs::read(source)?)?;
    let Bpe { vocab, merges } = input.model;
    ensure!(vocab.len() == 256000 && !merges.is_empty());
    let id = |s: &str| vocab.get(s).copied().context("Invalid BPE vocabulary");
    let mut bytes = vec![0; HEADER];
    bytes[..8].copy_from_slice(MAGIC);
    bytes[8..48].copy_from_slice(REV.as_bytes());
    // Only single Unicode scalars can start a word. All other vocabulary
    // entries are addressed by their IDs in the merge table.
    let mut chars: Vec<_> = vocab
        .iter()
        .filter_map(|(s, &i)| {
            let c = s.chars().next()?;
            (s.len() == c.len_utf8()).then_some((c as u32, i))
        })
        .collect();
    chars.sort_unstable();
    let mut symbols = vec![[EMPTY; 2]; (chars.len() * 2).next_power_of_two()];
    for (c, i) in chars {
        let mut j = bucket(c as u64, symbols.len());
        while symbols[j][0] != EMPTY {
            j = (j + 1) % symbols.len();
        }
        symbols[j] = [c, i];
    }
    let mut pairs = vec![[EMPTY; 4]; (merges.len() * 3 / 2).next_power_of_two()];
    for (rank, [l, r]) in merges.into_iter().enumerate() {
        let (a, b) = (id(&l)?, id(&r)?);
        let mut j = bucket((a as u64) << 32 | b as u64, pairs.len());
        while pairs[j][0] != EMPTY && pairs[j][..2] != [a, b] {
            j = (j + 1) % pairs.len();
        }
        pairs[j] = [a, b, rank as u32, id(&(l + &r))?];
    }
    for (slot, n) in bytes[48..60].as_chunks_mut::<4>().0.iter_mut().zip([
        symbols.len(),
        pairs.len(),
        input.added_tokens.len(),
    ]) {
        slot.copy_from_slice(&u32::try_from(n)?.to_le_bytes());
    }
    for b in 0..=255 {
        bytes.extend(
            if b == 9 {
                id("\t")?
            } else {
                id(&format!("<0x{b:02X}>"))?
            }
            .to_le_bytes(),
        );
    }
    bytes.extend_from_slice(bytemuck::cast_slice(&symbols));
    bytes.extend_from_slice(bytemuck::cast_slice(&pairs));
    for a in input.added_tokens {
        ensure!(!a.content.is_empty());
        bytes.extend(a.id.to_le_bytes());
        bytes.push(u8::try_from(a.content.len())?);
        bytes.extend(a.content.as_bytes());
    }
    let size = u32::try_from(bytes.len())?;
    bytes[60..64].copy_from_slice(&size.to_le_bytes());
    install::atomic(path, &bytes)
}

pub struct Tokenizer {
    map: Mmap,
    symbols: usize,
    pairs: usize,
}
impl Tokenizer {
    pub fn load(dir: &Path, home: &Path) -> Result<Self> {
        let path = home.join("tok-v1.bin");
        if let Ok(t) = Self::open(&path) {
            return Ok(t);
        }
        let scratch = std::env::var_os("FINDSTILL_READ_ONLY")
            .map(|_| tempfile::tempdir())
            .transpose()?;
        let home = scratch.as_ref().map_or(home, |d| d.path());
        install::private_dir(home)?;
        let path = home.join("tok-v1.bin");
        compile(&dir.join("tokenizer.json"), &path)?;
        Self::open(&path)
    }
    fn open(path: &Path) -> Result<Self> {
        // Cache writers only publish immutable files by atomic rename.
        let map = unsafe { Mmap::map(&File::open(path)?)? };
        ensure!(map.len() >= HEADER && &map[..8] == MAGIC && &map[8..48] == REV.as_bytes());
        let h: &[u32] = bytemuck::cast_slice(&map[48..64]);
        let (symbols, pairs) = (h[0] as usize, h[1] as usize);
        ensure!(
            symbols > 1
                && pairs > 1
                && symbols.is_power_of_two()
                && pairs.is_power_of_two()
                && h[3] as usize == map.len()
        );
        let mut rest = map
            .get(HEADER + 1024 + 8 * symbols + 16 * pairs..)
            .context("Invalid tables")?;
        for _ in 0..h[2] {
            ensure!(rest.len() >= 5 && rest[4] > 0);
            rest = rest
                .get(5 + rest[4] as usize..)
                .context("Invalid added token")?;
        }
        ensure!(rest.is_empty());
        Ok(Self {
            map,
            symbols,
            pairs,
        })
    }
    fn symbol(&self, c: u32) -> Option<u32> {
        let start = HEADER + 1024;
        let table: &[[u32; 2]] = bytemuck::cast_slice(&self.map[start..start + self.symbols * 8]);
        let mut j = bucket(c as u64, self.symbols);
        for _ in 0..self.symbols {
            let [key, id] = table[j];
            if key == c {
                return Some(id);
            }
            if key == EMPTY {
                break;
            }
            j = (j + 1) & (self.symbols - 1);
        }
        None
    }
    fn pair(&self, a: u32, b: u32) -> Option<(u32, u32)> {
        let start = HEADER + 1024 + self.symbols * 8;
        let table: &[[u32; 4]] = bytemuck::cast_slice(&self.map[start..start + self.pairs * 16]);
        let mut j = bucket((a as u64) << 32 | b as u64, self.pairs);
        for _ in 0..self.pairs {
            let [x, y, rank, id] = table[j];
            if x == a && y == b {
                return Some((rank, id));
            }
            if x == EMPTY {
                break;
            }
            j = (j + 1) & (self.pairs - 1);
        }
        None
    }
    fn span(&self, s: &str, out: &mut Vec<u32>) {
        let start = out.len();
        for c in s.chars() {
            let c = if c == ' ' { '▁' } else { c };
            if let Some(id) = self.symbol(c as u32) {
                out.push(id)
            } else {
                let fallback: &[u32] = bytemuck::cast_slice(&self.map[HEADER..HEADER + 1024]);
                out.extend(
                    c.encode_utf8(&mut [0; 4])
                        .bytes()
                        .map(|b| fallback[b as usize]),
                );
            }
        }
        // Keep ranks alongside live pairs. Only the two neighbors of a
        // merged symbol need fresh hash probes. Ties resolve left to right.
        let mut ranks: Vec<_> = out[start..]
            .windows(2)
            .map(|p| self.pair(p[0], p[1]))
            .collect();
        while let Some((i, (_, id))) = ranks
            .iter()
            .enumerate()
            .filter_map(|(i, r)| r.map(|r| (i, r)))
            .min_by_key(|(_, r)| r.0)
        {
            let j = start + i;
            out[j] = id;
            out.remove(j + 1);
            ranks.remove(i);
            if i > 0 {
                ranks[i - 1] = self.pair(out[j - 1], id)
            }
            if i < ranks.len() {
                ranks[i] = self.pair(id, out[j + 1])
            }
        }
    }
    pub fn ids(&self, mut s: &str) -> Vec<u32> {
        let mut out = Vec::with_capacity(64);
        let mut start = 0;
        while start < s.len() && out.len() < 63 {
            let rest = &s[start..];
            let mut found = None;
            if rest.starts_with(['<', '[', '\n', '\t', '▁']) {
                let mut a = &self.map[HEADER + 1024 + self.symbols * 8 + self.pairs * 16..];
                while !a.is_empty() {
                    let n = a[4] as usize;
                    if rest.as_bytes().starts_with(&a[5..5 + n]) && found.is_none_or(|(m, _)| n > m)
                    {
                        found = Some((n, u32::from_le_bytes(a[..4].try_into().unwrap())));
                    }
                    a = &a[5 + n..];
                }
            }
            if let Some((n, id)) = found {
                self.span(&s[..start], &mut out);
                out.push(id);
                s = &rest[n..];
                start = 0;
            } else {
                start += rest.chars().next().unwrap().len_utf8()
            }
        }
        if out.len() < 63 {
            self.span(s, &mut out)
        }
        out.truncate(63);
        out.push(1);
        out.resize(64, 0);
        out
    }
}

#[test]
fn gemma_reference() -> Result<()> {
    let Ok(dir) = crate::model::cache(false) else {
        return Ok(());
    };
    let temp = tempfile::tempdir()?;
    let t = Tokenizer::load(&dir, temp.path())?;
    for (s, ref_ids) in [
        ("a bicycle on a beach", &[235250, 34334, 611, 476, 8318][..]),
        (
            "un caffè a città di mare",
            &[549, 93509, 476, 35790, 751, 25243],
        ),
        ("snow on mountains", &[35514, 611, 17200]),
        ("flight deck at night", &[36531, 14833, 696, 3354]),
        ("a red car", &[235250, 3118, 1226]),
        (
            "à è ü ß 12345.6",
            &[
                235388, 4039, 3852, 110870, 235248, 235274, 235284, 235304, 235310, 235308, 235265,
                235318,
            ],
        ),
        (
            "👨‍👩‍👧‍👦 🌅 🐶",
            &[
                241568, 235879, 241355, 235879, 244355, 235879, 244670, 235248, 245519, 235248,
                241878,
            ],
        ),
        (
            "東京の街、你好世界",
            &[19485, 235372, 236883, 235394, 87139, 9979],
        ),
        ("a  b   c    ", &[235250, 139, 235268, 140, 235260, 141]),
        ("<bos>hello<eos>", &[2, 17534, 1]),
        (
            "abc...!? - (test) €25,99",
            &[
                21060, 955, 29675, 728, 591, 2195, 235275, 8296, 235284, 235308, 235269, 235315,
                235315,
            ],
        ),
        ("", &[]),
    ] {
        let mut expected = ref_ids.to_vec();
        expected.push(1);
        expected.resize(64, 0);
        assert_eq!(t.ids(s), expected, "{s}");
    }
    let mut long = vec![235274; 63];
    long.push(1);
    assert_eq!(t.ids(&"1".repeat(150)), long);
    if let Some(path) = std::env::var_os("FINDSTILL_TOKEN_REFERENCE") {
        let refs: HashMap<String, Vec<u32>> = serde_json::from_reader(File::open(path)?)?;
        for (q, ids) in refs {
            assert_eq!(t.ids(&q), ids, "{q:?}")
        }
    }
    Ok(())
}
