//! What loading a PDF would take. The library reads each object that the file's table of places names, however many entries name the same
//! place, and while it reads a stream it looks up the length, which can lead to another stream, and so on without an end. So each object is
//! read here by itself first, in which nothing is looked up, and added up.
//!
//! The library's own parser does that, on a copy of the file with a table that only has this one place. So nothing is understood in
//! another way here.

use super::{name_at, skip, unpacked, ALL, TOO_MUCH};
use pdf_extract::{Dictionary, Document, Object, ObjectId, Stream};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

/// Entries in all tables of a file.
const ENTRIES: usize = 3_000_000;
/// Bytes that the objects of a file may take in memory, roughly.
const ROOM: usize = 2_000_000_000;
/// What a number or name takes, which can be two bytes in the file.
const NODE: usize = size_of::<Object>();
/// How long the library may take to read all entries one after another. It is measured here for each place, and counts for each entry.
const TIME: Duration = Duration::from_secs(30);
const TOO_LONG: &str = "This PDF is not read, since it would take too long.";
const TANGLED: &str = "This PDF is not read, since the lengths in it lead from one stream to another.";
const WRONG: &str = "This PDF can't be read: its table of places is wrong.";
const HEAD: &[u8] = b"%PDF-1.4\n1\n";

enum Place {
    At(usize),
    /// Packed in this stream.
    In(u32),
}

/// The file with a table of one place, which can be changed.
struct Probe {
    file: Vec<u8>,
    entry: usize,
}

impl Probe {
    fn new(bytes: &[u8]) -> Probe {
        let mut file = [HEAD, bytes, b"\nxref\n0 1\n"].concat();
        let entry = file.len();
        file.extend(format!("0000000000 00000 n \ntrailer<</Size 1>>\nstartxref\n{}\n%%EOF", entry - 9).bytes());
        Probe { file, entry }
    }

    /// The object at this place of the file, with the number that stands there. The length of a stream is not looked up, so one with a length elsewhere has no content.
    fn object(&mut self, at: usize) -> Option<(u32, Object)> {
        let place = format!("{:010}", at + HEAD.len());
        self.file[self.entry..self.entry + 10].copy_from_slice(place.as_bytes());
        let ((id, _), mut object) = Document::load_mem(&self.file).ok()?.objects.into_iter().next()?;
        if let Object::Stream(s) = &mut object {
            // It can stand in packed bytes by chance, or so that these are read in another way here.
            while let Some(i) = find(&s.content, HIDDEN) {
                s.content[i + 6] = b'm';
            }
        }
        Some((id, object))
    }
}

/// How the name `/ObjStm` stands in the copy, so that the library does not unpack such a stream at once.
const HIDDEN: &[u8] = b"/ObjSt_";

fn find(bytes: &[u8], what: &[u8]) -> Option<usize> {
    bytes.windows(what.len()).position(|w| w == what)
}

/// The dictionary that begins here.
fn dictionary(bytes: &[u8]) -> Option<Dictionary> {
    let start = [b"0 0 obj ", &bytes[..bytes.len().min(100_000)]].concat();
    match Probe::new(&start).object(0)?.1 {
        Object::Dictionary(d) => Some(d),
        Object::Stream(s) => Some(s.dict),
        _ => None,
    }
}

fn number(bytes: &[u8], i: &mut usize) -> Option<usize> {
    *i += bytes[*i..].iter().take_while(|b| b.is_ascii_whitespace()).count();
    let digits = bytes[*i..].iter().take_while(|b| b.is_ascii_digit()).count();
    let n = std::str::from_utf8(&bytes[*i..*i + digits]).ok()?.parse().ok()?;
    *i += digits;
    Some(n)
}

/// Where the library begins, which looks for it in the same way.
fn start(bytes: &[u8]) -> Option<usize> {
    let last = |from: usize, to: usize, what: &[u8]| bytes.get(from..to)?.windows(what.len()).rposition(|w| w == what).map(|p| from + p);
    let end = last(bytes.len().saturating_sub(512), bytes.len(), b"%%EOF").filter(|e| *e > 25)?;
    let mut i = last(end - 25, end, b"startxref")? + 9;
    i = skip_space(bytes, i);
    i += usize::from(bytes.get(i) == Some(&b'+'));
    number(bytes, &mut i)
}

fn skip_space(bytes: &[u8], i: usize) -> usize {
    i + bytes[i..].iter().take_while(|b| b.is_ascii_whitespace()).count()
}

struct Places {
    all: BTreeMap<u32, Place>,
    /// Those of the table that is read now.
    table: BTreeMap<u32, Place>,
    entries: usize,
    encrypted: bool,
}

impl Places {
    fn of(bytes: &[u8], probe: &mut Probe) -> Result<Places, &'static str> {
        let mut p = Places { all: BTreeMap::new(), table: BTreeMap::new(), entries: 0, encrypted: false };
        let mut trailer = p.table(bytes, start(bytes).ok_or(WRONG)?, probe)?;
        p.encrypted = trailer.get(b"Encrypt").is_ok();
        let place = |d: &Dictionary, key: &[u8]| d.get(key).and_then(Object::as_i64).ok();
        // A second table can only come with the first of the earlier ones.
        let mut beside = place(&trailer, b"XRefStm");
        let (mut seen, since) = (HashSet::new(), Instant::now());
        while let Some(before) = place(&trailer, b"Prev").filter(|b| seen.insert(*b)) {
            if since.elapsed() > TIME {
                return Err(TOO_LONG);
            }
            trailer = p.table(bytes, usize::try_from(before).map_err(|_| WRONG)?, probe)?;
            if let Some(b) = beside.take() {
                p.table(bytes, usize::try_from(b).map_err(|_| WRONG)?, probe)?;
            }
        }
        Ok(p)
    }

    /// Within one table, the last entry for a number counts.
    fn add(&mut self, id: usize, place: Option<Place>) -> Result<(), &'static str> {
        self.entries += 1;
        if self.entries > ENTRIES {
            return Err(TOO_MUCH);
        }
        if let Some(p) = place {
            self.table.insert(id as u32, p);
        }
        Ok(())
    }

    /// Reads the table here, and gives what stands behind it. The newest table is read first, and counts.
    fn table(&mut self, bytes: &[u8], at: usize, probe: &mut Probe) -> Result<Dictionary, &'static str> {
        let trailer = self.read(bytes, at, probe)?;
        for (id, place) in std::mem::take(&mut self.table) {
            self.all.entry(id).or_insert(place);
        }
        Ok(trailer)
    }

    fn read(&mut self, bytes: &[u8], at: usize, probe: &mut Probe) -> Result<Dictionary, &'static str> {
        if !bytes.get(at..).ok_or(WRONG)?.starts_with(b"xref") {
            return self.packed(probe.object(at).and_then(|(_, o)| o.as_stream().ok().cloned()).ok_or(WRONG)?);
        }
        let (mut i, mut id) = (at + 4, 0);
        loop {
            let from = i;
            let Some(first) = number(bytes, &mut i).filter(|_| number(bytes, &mut i).is_some()) else {
                i = from;
                break;
            };
            let next = skip_space(bytes, i);
            match bytes.get(next) {
                Some(kind @ (b'n' | b'f')) => {
                    self.add(id, (*kind == b'n').then_some(Place::At(first)))?;
                    (i, id) = (next + 1, id.wrapping_add(1));
                }
                _ => id = first,
            }
        }
        let i = skip(bytes, i);
        let rest = bytes[i..].strip_prefix(b"trailer").ok_or(WRONG)?;
        dictionary(rest).ok_or(WRONG)
    }

    /// The same for a table that is a stream.
    fn packed(&mut self, stream: Stream) -> Result<Dictionary, &'static str> {
        let numbers = |key: &[u8]| -> Option<Vec<i64>> { stream.dict.get(key).ok()?.as_array().ok()?.iter().map(|n| n.as_i64().ok()).collect() };
        let size = stream.dict.get(b"Size").and_then(Object::as_i64).map_err(|_| WRONG)?;
        let widths = numbers(b"W").filter(|w| w.len() >= 3 && w.iter().all(|w| (0..=16).contains(w)) && w[..3].iter().any(|w| *w > 0)).ok_or(WRONG)?;
        let content = unpacked(&stream);
        let mut left = content.as_slice();
        let mut field = |i: usize| -> Result<Option<usize>, &'static str> {
            let width = widths[i] as usize;
            let (field, rest) = left.split_at_checked(width).ok_or(WRONG)?;
            left = rest;
            Ok((width > 0).then(|| field.iter().fold(0u32, |n, b| n << 8 | u32::from(*b)) as usize))
        };
        for section in numbers(b"Index").unwrap_or_else(|| vec![0, size]).as_chunks::<2>().0 {
            for i in 0..section[1] {
                let kind = field(0)?.unwrap_or(1);
                // Any other kind has no further fields for the library.
                if kind > 2 {
                    self.add(0, None)?;
                    continue;
                }
                let second = field(1)?.unwrap_or(0);
                field(2)?;
                let place = match kind {
                    1 => Some(Place::At(second)),
                    2 => Some(Place::In(second as u32)),
                    _ => None,
                };
                self.add(section[0].wrapping_add(i) as usize, place)?;
            }
        }
        Ok(stream.dict)
    }
}

/// What is known of the object at a place.
#[derive(Default)]
struct Found {
    is_number: bool,
    is_stream: bool,
    /// Holds other objects.
    is_packed: bool,
    /// Where its length stands.
    length: Option<ObjectId>,
    size: usize,
    took: Duration,
}

/// Roughly the bytes that an object takes in memory. The parser goes only so deep, so this does too.
fn heft(object: &Object) -> usize {
    let of = |d: &Dictionary| d.iter().map(|(k, v)| NODE + k.len() + heft(v)).sum::<usize>();
    NODE + match object {
        Object::Array(a) => a.iter().map(heft).sum(),
        Object::Dictionary(d) => of(d),
        Object::Stream(s) => of(&s.dict) + s.content.len(),
        Object::String(s, _) | Object::Name(s) => s.len(),
        _ => 0,
    }
}

/// Roughly the bytes that the object takes in memory which begins here, with all that is in it.
fn extent(bytes: &[u8], at: usize) -> usize {
    let (mut i, mut depth, mut nodes) = (at, 0usize, 0);
    loop {
        i = skip(bytes, i);
        nodes += 1;
        let two = bytes.get(i..i + 2).unwrap_or_default();
        i = match bytes.get(i) {
            None => return bytes.len() - at.min(bytes.len()) + nodes * NODE,
            Some(b'[') => {
                depth += 1;
                i + 1
            }
            Some(b'<') if two == b"<<" => {
                depth += 1;
                i + 2
            }
            // Text in hex can have spaces in it.
            Some(b'<') => i + 1 + bytes[i + 1..].iter().take_while(|b| **b != b'>').count() + 1,
            Some(b']') => {
                depth = depth.saturating_sub(1);
                i + 1
            }
            Some(b'>') if two == b">>" => {
                depth = depth.saturating_sub(1);
                i + 2
            }
            Some(b'(') => {
                let (mut open, mut j) = (1, i + 1);
                while let Some(b) = bytes.get(j).filter(|_| open > 0) {
                    match b {
                        b'\\' => j += 1,
                        b'(' => open += 1,
                        b')' => open -= 1,
                        _ => {}
                    }
                    j += 1;
                }
                j
            }
            Some(b'/') => name_at(bytes, i).1,
            Some(_) => i + 1 + bytes[i + 1..].iter().take_while(|b| !b.is_ascii_whitespace() && !b"()<>[]{}/%".contains(b)).count(),
        };
        if depth == 0 {
            return i.min(bytes.len()) - at + nodes * NODE;
        }
    }
}

/// All that is added up.
struct Sum<'a> {
    bytes: &'a [u8],
    probe: Probe,
    places: BTreeMap<u32, Place>,
    found: HashMap<usize, Found>,
    /// What it takes to unpack the objects of a stream.
    unpacks: HashMap<usize, (usize, Duration)>,
    /// The largest number that any object of this name holds. The library looks a length up by the table, and once more by what stands at
    /// the objects themselves.
    numbers: HashMap<u32, usize>,
    /// Objects that only lead to another one.
    leads: HashSet<u32>,
    took: Duration,
}

impl Sum<'_> {
    /// Looks at the object at this place, once.
    fn look(&mut self, at: usize) -> Result<&Found, &'static str> {
        if !self.found.contains_key(&at) {
            let since = Instant::now();
            let object = if at < self.bytes.len() { self.probe.object(at) } else { None };
            let mut f = Found::default();
            if let Some((id, o)) = &object {
                if let Ok(n) = o.as_i64() {
                    f.is_number = true;
                    self.is_number(*id, usize::try_from(n).unwrap_or(0));
                } else if o.as_reference().is_ok() {
                    self.leads.insert(*id);
                }
                f.size = heft(o);
                if let Ok(s) = o.as_stream() {
                    (f.is_stream, f.is_packed) = (true, s.dict.has_type(b"ObjSt_"));
                    f.length = s.dict.get(b"Length").and_then(Object::as_reference).ok();
                }
            }
            f.took = since.elapsed();
            self.found.insert(at, f);
        }
        Ok(&self.found[&at])
    }

    /// One that leads behind the end of the file is not used.
    fn is_number(&mut self, id: u32, n: usize) {
        if n <= self.bytes.len() {
            let known = self.numbers.entry(id).or_default();
            *known = n.max(*known);
        }
    }

    fn spend(&mut self, took: Duration) -> Result<(), &'static str> {
        self.took += took;
        if self.took > TIME { Err(TOO_LONG) } else { Ok(()) }
    }

    /// The bytes that a stream with other objects unpacks to, and those objects one by one, which can overlap.
    fn unpacks(&mut self, at: usize) -> Result<usize, &'static str> {
        if let Some((n, took)) = self.unpacks.get(&at).copied() {
            self.spend(took)?;
            return Ok(n);
        }
        let since = Instant::now();
        let mut all = 0usize;
        if let Some((_, Object::Stream(mut s))) = self.probe.object(at) {
            let length = self.found.get(&at).and_then(|f| f.length).and_then(|l| self.numbers.get(&l.0)).copied();
            if let Some((from, length)) = s.start_position.and_then(|p| p.checked_sub(HEAD.len())).zip(length) {
                s.set_content(self.bytes.get(from..from.saturating_add(length)).unwrap_or_default().to_vec());
            }
            let content = unpacked(&s);
            let first = s.dict.get(b"First").and_then(Object::as_i64).ok().and_then(|f| usize::try_from(f).ok()).unwrap_or(0);
            let index = content.get(..first).and_then(|i| std::str::from_utf8(i).ok()).unwrap_or_default();
            all = content.len();
            let words: Vec<Option<u32>> = index.split_whitespace().map(|n| n.parse().ok()).collect();
            for (id, place) in words.as_chunks::<2>().0.iter().filter_map(|[id, place]| Some(((*id)?, first.saturating_add((*place)? as usize)))) {
                if place >= content.len() {
                    continue;
                }
                let mut i = place + usize::from(content[place] == b'+');
                if let Some(n) = number(&content, &mut i) {
                    self.is_number(id, n);
                    // Such as `7 0 R`.
                    if number(&content, &mut i).is_some() && content.get(skip(&content, i)) == Some(&b'R') {
                        self.leads.insert(id);
                    }
                }
                all += extent(&content, place);
                if all > ROOM || since.elapsed() > TIME {
                    break;
                }
            }
        }
        self.unpacks.insert(at, (all, since.elapsed()));
        self.spend(since.elapsed())?;
        Ok(all)
    }

    /// Whether the length of a stream is found without going on from stream to stream. Gives the bytes that have to be unpacked for it.
    fn length(&mut self, id: ObjectId, deeper: bool) -> Result<usize, &'static str> {
        match self.places.get(&id.0) {
            None => Ok(0),
            Some(Place::At(at)) => {
                let at = *at;
                let f = self.look(at)?;
                // Nor may what is no number take its time.
                if f.is_stream || !f.is_number && f.size > 10 * NODE {
                    return Err(TANGLED);
                }
                // The library reads it again for each stream.
                let took = f.took;
                self.spend(took)?;
                Ok(0)
            }
            Some(Place::In(_)) if !deeper => Err(TANGLED),
            Some(Place::In(stream)) => {
                let Some(Place::At(at)) = self.places.get(stream) else { return Err(TANGLED) };
                let at = *at;
                if let Some(l) = self.look(at)?.length {
                    self.length(l, false)?;
                }
                self.unpacks(at)
            }
        }
    }
}

/// Why the library must not load this file, if so.
pub fn refuses(bytes: &[u8]) -> Result<(), &'static str> {
    if find(bytes, HIDDEN).is_some() {
        return Err(WRONG);
    }
    // The library would unpack such a stream at once. Under another name it does not.
    let (mut plain, mut i) = (bytes.to_vec(), 0);
    while let Some(at) = bytes[i..].iter().position(|b| *b == b'/') {
        let from = i + at;
        let (name, end) = name_at(bytes, from);
        if name == b"ObjStm" {
            if end - from != 7 {
                return Err(WRONG);
            }
            plain[end - 1] = b'_';
        }
        i = end;
    }
    let mut probe = Probe::new(&plain);
    let Places { all, encrypted, .. } = Places::of(bytes, &mut probe)?;
    let used: Vec<usize> = all.values().filter_map(|p| if let Place::At(at) = p { Some(*at) } else { None }).collect();
    let mut sum = Sum { bytes, probe, places: all, found: HashMap::new(), unpacks: HashMap::new(), numbers: HashMap::new(), leads: HashSet::new(), took: Duration::ZERO };
    // An encrypted file is first cut into pieces, each up to the next end of an object.
    let ends: Vec<usize> = if encrypted { bytes.windows(6).enumerate().filter(|(_, w)| *w == b"endobj").map(|(i, _)| i).collect() } else { vec![] };
    let (mut room, mut work) = (0usize, 0usize);
    // All numbers first, since they say how long the streams are.
    for at in &used {
        let &Found { size, took, .. } = sum.look(*at)?;
        room = room.saturating_add(size + NODE);
        if room > ROOM {
            return Err(TOO_MUCH);
        }
        sum.spend(took)?;
    }
    for at in &used {
        if sum.look(*at)?.is_packed {
            room = room.saturating_add(sum.unpacks(*at)?);
        }
        if room > ROOM {
            return Err(TOO_MUCH);
        }
    }
    for at in used {
        let length = sum.look(at)?.length;
        if encrypted {
            let end = ends.get(ends.partition_point(|e| *e < at)).copied().unwrap_or(bytes.len());
            room = room.saturating_add(end.saturating_sub(at));
        }
        if let Some(l) = length {
            work = work.saturating_add(sum.length(l, true)?);
            if sum.leads.contains(&l.0) {
                return Err(TANGLED);
            }
            room = room.saturating_add(sum.numbers.get(&l.0).copied().unwrap_or(0).min(bytes.len() - at.min(bytes.len())));
        }
        if room > ROOM || work > ALL {
            return Err(TOO_MUCH);
        }
    }
    Ok(())
}
