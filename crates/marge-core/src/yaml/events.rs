//! libyaml's events, the one place in Marge with unsafe code: a safe face
//! on `unsafe-libyaml`, which is the C library the oracle reads YAML with,
//! translated. A pure Rust parser would follow YAML 1.2, and refuse files
//! the oracle reads; the safe port of libyaml panics on some tags.

use std::ffi::{CStr, c_char};
use std::marker::PhantomData;
use std::mem::MaybeUninit;

use unsafe_libyaml as unsafe_sys;

#[derive(Debug)]
pub enum Event {
    /// The start or end of the stream or a document's end.
    Bound,
    StreamEnd,
    DocumentStart,
    Alias { anchor: String },
    Scalar { anchor: Option<String>, tag: Option<String>, value: String, plain: bool },
    SequenceStart { anchor: Option<String>, tag: Option<String> },
    MappingStart { anchor: Option<String>, tag: Option<String> },
    /// The end of a sequence or a mapping.
    End,
}

pub struct Events<'t> {
    /// On the heap: libyaml keeps pointers into it, so it must not move.
    parser: Box<MaybeUninit<unsafe_sys::yaml_parser_t>>,
    done: bool,
    text: PhantomData<&'t str>,
}

impl<'t> Events<'t> {
    pub fn new(text: &'t str) -> Self {
        let mut parser = Box::new(MaybeUninit::<unsafe_sys::yaml_parser_t>::uninit());
        let p = parser.as_mut_ptr();
        // SAFETY: `p` is writable and `initialize` writes all of it. libyaml
        // reads `text` through the pointer for as long as it parses, which
        // the lifetime keeps within that of `text`.
        unsafe {
            assert!(unsafe_sys::yaml_parser_initialize(p).ok, "out of memory");
            unsafe_sys::yaml_parser_set_encoding(p, unsafe_sys::YAML_UTF8_ENCODING);
            unsafe_sys::yaml_parser_set_input_string(p, text.as_ptr(), text.len() as u64);
        }
        Events { parser, done: false, text: PhantomData }
    }

    /// The next event and its line, counted from 1; `None` after the end
    /// of the stream or an error.
    pub fn next(&mut self) -> Option<Result<(Event, u64), String>> {
        if self.done {
            return None;
        }
        let p = self.parser.as_mut_ptr();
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
        // SAFETY: `new` initialised the parser, and nothing else frees it.
        unsafe { unsafe_sys::yaml_parser_delete(self.parser.as_mut_ptr()) }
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
                    plain: s.style == unsafe_sys::YAML_PLAIN_SCALAR_STYLE,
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
        format!("{context}{problem}, at line {} column {}", parser.problem_mark.line + 1, parser.problem_mark.column + 1)
    }
}
