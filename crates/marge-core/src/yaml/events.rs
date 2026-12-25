//! libyaml's events, the one place in Marge with unsafe code: a safe face
//! on `unsafe-libyaml`, which is the C library the oracle reads YAML with,
//! translated. A pure Rust parser would follow YAML 1.2, and refuse files
//! the oracle reads; the safe port of libyaml panics on some tags.

use std::ffi::{CStr, c_char};
use std::marker::PhantomData;
use std::mem::MaybeUninit;

use unsafe_libyaml as unsafe_sys;

/// Problems after which the oracle can still read a file: it tries again
/// with a loader written in Python, which accepts a little more. Found by
/// reading damaged texts with both (docs/yaml-parsers.md).
const SECOND_LOADER: [&str; 5] = [
    "found unexpected ':'",
    "found a tab character where an indentation space is expected",
    "did not find expected ',' or ']'",
    "found unknown directive name",
    "found invalid Unicode character escape code",
];
pub const SECOND_LOADER_NOTE: &str = " (Home Assistant may still read this; Marge does not)";

#[derive(Debug)]
pub enum Event {
    /// The start or end of the stream or a document's end.
    Bound,
    StreamEnd,
    DocumentStart,
    Alias { anchor: String },
    /// `plain`: to be read as unquoted text, which `! 'on'` is as well.
    Scalar { anchor: Option<String>, tag: Option<String>, value: String, plain: bool },
    SequenceStart { anchor: Option<String>, tag: Option<String> },
    MappingStart { anchor: Option<String>, tag: Option<String> },
    /// The end of a sequence or a mapping.
    End,
}

pub struct Events<'t> {
    /// From `Box::into_raw`, and only ever this pointer: libyaml keeps
    /// others into what it points to, which moving a `Box` would make
    /// invalid even though the memory stays where it is (`scripts/miri.sh`).
    parser: *mut unsafe_sys::yaml_parser_t,
    done: bool,
    text: PhantomData<&'t str>,
}

impl<'t> Events<'t> {
    pub fn new(text: &'t str) -> Self {
        let p = Box::into_raw(Box::new(MaybeUninit::<unsafe_sys::yaml_parser_t>::uninit())).cast::<unsafe_sys::yaml_parser_t>();
        // SAFETY: `p` is writable and `initialize` writes all of it. libyaml
        // reads `text` through the pointer for as long as it parses, which
        // the lifetime keeps within that of `text`.
        unsafe {
            assert!(unsafe_sys::yaml_parser_initialize(p).ok, "out of memory");
            // The encoding is left to libyaml, which finds UTF-8, as a
            // `str` is: finding it is what takes off a byte-order mark.
            unsafe_sys::yaml_parser_set_input_string(p, text.as_ptr(), text.len() as u64);
        }
        Events { parser: p, done: false, text: PhantomData }
    }

    /// The next event and its line, counted from 1; `None` after the end
    /// of the stream or an error.
    pub fn next(&mut self) -> Option<Result<(Event, u64), String>> {
        if self.done {
            return None;
        }
        let p = self.parser;
        let mut event = MaybeUninit::<unsafe_sys::yaml_event_t>::uninit();
        // SAFETY: `new` initialised the parser. `parse` writes the event
        // when it succeeds, and only then is it read, and freed once.
        unsafe {
            if unsafe_sys::yaml_parser_parse(p, event.as_mut_ptr()).fail {
                self.done = true;
                return Some(Err(failure(p)));
            }
            let event = event.assume_init_mut();
            let read = convert(event);
            let line = event.start_mark.line + 1;
            unsafe_sys::yaml_event_delete(event);
            self.done = matches!(read, Event::StreamEnd);
            Some(Ok((read, line)))
        }
    }
}

impl Drop for Events<'_> {
    fn drop(&mut self) {
        // SAFETY: `new` initialised the parser and made the box, and
        // nothing else frees either.
        unsafe {
            unsafe_sys::yaml_parser_delete(self.parser);
            drop(Box::from_raw(self.parser.cast::<MaybeUninit<unsafe_sys::yaml_parser_t>>()));
        }
    }
}

/// SAFETY: `event` is one libyaml has just written.
unsafe fn convert(event: &unsafe_sys::yaml_event_t) -> Event {
    // SAFETY: the type says which part of the union was written, and its
    // pointers are null or to text ended by a zero, except a scalar's
    // value, which has its length beside it. All of it is UTF-8, as the
    // text given was; were it not, it is made so.
    unsafe {
        match event.type_ {
            unsafe_sys::YAML_STREAM_END_EVENT => Event::StreamEnd,
            unsafe_sys::YAML_DOCUMENT_START_EVENT => Event::DocumentStart,
            unsafe_sys::YAML_ALIAS_EVENT => Event::Alias { anchor: text(event.data.alias.anchor).unwrap_or_default() },
            unsafe_sys::YAML_SCALAR_EVENT => {
                let s = event.data.scalar;
                Event::Scalar {
                    anchor: text(s.anchor),
                    tag: text(s.tag),
                    value: String::from_utf8_lossy(std::slice::from_raw_parts(s.value, s.length as usize)).into_owned(),
                    plain: s.plain_implicit,
                }
            }
            unsafe_sys::YAML_SEQUENCE_START_EVENT => {
                let s = event.data.sequence_start;
                Event::SequenceStart { anchor: text(s.anchor), tag: text(s.tag) }
            }
            unsafe_sys::YAML_MAPPING_START_EVENT => {
                let s = event.data.mapping_start;
                Event::MappingStart { anchor: text(s.anchor), tag: text(s.tag) }
            }
            unsafe_sys::YAML_SEQUENCE_END_EVENT | unsafe_sys::YAML_MAPPING_END_EVENT => Event::End,
            _ => Event::Bound,
        }
    }
}

/// SAFETY: `p` is null or points to bytes ended by a zero.
unsafe fn text(p: *const u8) -> Option<String> {
    // SAFETY: as above.
    (!p.is_null()).then(|| unsafe { CStr::from_ptr(p.cast::<c_char>()) }.to_string_lossy().into_owned())
}

/// SAFETY: `p` is an initialised parser that has just failed.
unsafe fn failure(p: *mut unsafe_sys::yaml_parser_t) -> String {
    // SAFETY: the problem and its context are null or text of libyaml's own.
    unsafe {
        let parser = &*p;
        let problem = text(parser.problem.cast()).unwrap_or_else(|| "cannot be read".into());
        let context = text(parser.context.cast()).map(|c| format!("{c}, ")).unwrap_or_default();
        let more = if SECOND_LOADER.contains(&problem.as_str()) { SECOND_LOADER_NOTE } else { "" };
        format!("{context}{problem}, at line {} column {}{more}", parser.problem_mark.line + 1, parser.problem_mark.column + 1)
    }
}
