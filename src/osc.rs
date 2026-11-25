//! A streaming scanner for OSC (Operating System Command) sequences in a
//! terminal's output.
//!
//! Everything that is not an OSC the caller wants passes through byte for
//! byte, in order, as soon as it is known not to be one. An OSC is `ESC ]`,
//! its payload, and a terminator: BEL, or ST (`ESC \`). The one-byte C1 forms
//! (0x9D, 0x9C) are not recognized: in UTF-8 output those bytes belong to
//! characters. A sequence may be split across any number of reads.
//!
//! The pattern matcher this replaces, osc52pty's `parser.go`
//! (github.com/regulad/osc52pty), matched one fixed prefix and BEL only.

/// The longest OSC payload held before giving up and passing it through. An
/// OSC 52 copy is base64, so this allows about 6 MiB of copied text.
pub const MAX_PAYLOAD: usize = 8 * 1024 * 1024;

const ESC: u8 = 0x1b;
const BEL: u8 = 0x07;

#[derive(Debug, PartialEq, Eq)]
pub enum Event<'a> {
    /// Bytes for the terminal, unchanged.
    Output(&'a [u8]),
    /// A complete OSC that the filter claimed: its payload, without
    /// `ESC ]` and the terminator.
    Osc(Vec<u8>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Ground,
    /// Saw ESC; it might start an OSC.
    Escape,
    /// Inside an OSC payload.
    Osc,
    /// Saw ESC inside an OSC payload; `\` makes it ST.
    OscEscape,
}

pub struct Scanner<F> {
    state: State,
    payload: Vec<u8>,
    /// Whether an OSC with this payload is the caller's to handle; any other
    /// passes through to the terminal, terminator and all.
    claims: F,
}

impl<F: FnMut(&[u8]) -> bool> Scanner<F> {
    pub fn new(claims: F) -> Self {
        Self { state: State::Ground, payload: Vec::new(), claims }
    }

    /// Feeds one read's worth of output and calls `emit` with what comes of
    /// it, in order.
    pub fn feed(&mut self, data: &[u8], mut emit: impl FnMut(Event<'_>)) {
        // Start of the run of plain output not yet emitted.
        let mut run = 0;
        let mut i = 0;
        while i < data.len() {
            let byte = data[i];
            match self.state {
                State::Ground => {
                    if byte == ESC {
                        if run < i {
                            emit(Event::Output(&data[run..i]));
                        }
                        self.state = State::Escape;
                        run = i + 1;
                    }
                }
                State::Escape => {
                    if byte == b']' {
                        self.state = State::Osc;
                        self.payload.clear();
                        run = i + 1;
                    } else {
                        // Not an OSC: the held ESC goes out, and this byte is
                        // looked at again from the ground state, since it may
                        // be another ESC.
                        emit(Event::Output(&[ESC]));
                        self.state = State::Ground;
                        run = i;
                        continue;
                    }
                }
                State::Osc => match byte {
                    BEL => {
                        self.finish(BEL_TERMINATOR, &mut emit);
                        run = i + 1;
                    }
                    ESC => self.state = State::OscEscape,
                    _ => {
                        if self.payload.len() >= MAX_PAYLOAD {
                            self.abandon(&mut emit);
                            run = i;
                            continue;
                        }
                        self.payload.push(byte);
                    }
                },
                State::OscEscape => {
                    if byte == b'\\' {
                        self.finish(ST_TERMINATOR, &mut emit);
                        run = i + 1;
                    } else {
                        // ESC cancels an unfinished OSC (ECMA-48). What was
                        // held goes to the terminal as it came, and the ESC
                        // starts over.
                        self.abandon(&mut emit);
                        self.state = State::Escape;
                        run = i;
                        continue;
                    }
                }
            }
            i += 1;
        }
        if self.state == State::Ground && run < data.len() {
            emit(Event::Output(&data[run..]));
        }
    }

    fn finish(&mut self, terminator: &[u8], emit: &mut impl FnMut(Event<'_>)) {
        self.state = State::Ground;
        let payload = std::mem::take(&mut self.payload);
        if (self.claims)(&payload) {
            emit(Event::Osc(payload));
        } else {
            let mut raw = Vec::with_capacity(payload.len() + 4);
            raw.extend_from_slice(b"\x1b]");
            raw.extend_from_slice(&payload);
            raw.extend_from_slice(terminator);
            emit(Event::Output(&raw));
        }
    }

    /// Hands an unfinished OSC to the terminal as it came.
    fn abandon(&mut self, emit: &mut impl FnMut(Event<'_>)) {
        self.state = State::Ground;
        let payload = std::mem::take(&mut self.payload);
        let mut raw = Vec::with_capacity(payload.len() + 2);
        raw.extend_from_slice(b"\x1b]");
        raw.extend_from_slice(&payload);
        emit(Event::Output(&raw));
    }
}

const BEL_TERMINATOR: &[u8] = &[BEL];
const ST_TERMINATOR: &[u8] = b"\x1b\\";

/// The OSC's number: the digits before the first `;`, or the whole payload.
pub fn number(payload: &[u8]) -> &[u8] {
    payload.split(|&b| b == b';').next().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq, Eq)]
    enum Owned {
        Output(Vec<u8>),
        Osc(Vec<u8>),
    }

    /// Feeds `chunks` in order, claiming OSC 52 and 777, and returns the
    /// output joined into runs, with the claimed OSCs between them.
    fn scan(chunks: &[&[u8]]) -> Vec<Owned> {
        let mut scanner = Scanner::new(|p: &[u8]| matches!(number(p), b"52" | b"777"));
        let mut out: Vec<Owned> = Vec::new();
        for chunk in chunks {
            scanner.feed(chunk, |event| match event {
                Event::Output(bytes) => match out.last_mut() {
                    Some(Owned::Output(run)) => run.extend_from_slice(bytes),
                    _ => out.push(Owned::Output(bytes.to_vec())),
                },
                Event::Osc(payload) => out.push(Owned::Osc(payload)),
            });
        }
        out
    }

    fn out(bytes: &[u8]) -> Owned {
        Owned::Output(bytes.to_vec())
    }

    fn osc(bytes: &[u8]) -> Owned {
        Owned::Osc(bytes.to_vec())
    }

    #[test]
    fn plain_output_passes_through() {
        assert_eq!(scan(&[b"hello\r\n"]), [out(b"hello\r\n")]);
    }

    #[test]
    fn claims_an_osc_ended_by_bel() {
        assert_eq!(scan(&[b"a\x1b]52;c;aGk=\x07b"]), [out(b"a"), osc(b"52;c;aGk="), out(b"b")]);
    }

    #[test]
    fn claims_an_osc_ended_by_st() {
        assert_eq!(scan(&[b"\x1b]777;notify;T;B\x1b\\"]), [osc(b"777;notify;T;B")]);
    }

    #[test]
    fn an_osc_split_at_every_byte() {
        let whole = b"x\x1b]52;c;aGk=\x1b\\y";
        let chunks: Vec<&[u8]> = whole.chunks(1).collect();
        assert_eq!(scan(&chunks), [out(b"x"), osc(b"52;c;aGk="), out(b"y")]);
    }

    #[test]
    fn other_oscs_pass_through_unchanged() {
        let title = b"\x1b]0;my title\x07\x1b]8;;https://example.com\x1b\\";
        assert_eq!(scan(&[title]), [out(title)]);
    }

    #[test]
    fn other_escape_sequences_pass_through() {
        let csi = b"\x1b[1;31mred\x1b[0m\x1b\x1b[K";
        assert_eq!(scan(&[csi]), [out(csi)]);
    }

    #[test]
    fn an_esc_at_the_end_of_a_read_is_held_until_the_next() {
        assert_eq!(scan(&[b"a\x1b", b"[Kb"]), [out(b"a\x1b[Kb")]);
    }

    #[test]
    fn an_esc_cancels_an_unfinished_osc() {
        assert_eq!(scan(&[b"\x1b]52;c;aG\x1b[Kz"]), [out(b"\x1b]52;c;aG\x1b[Kz")]);
    }

    #[test]
    fn an_oversized_osc_passes_through() {
        let mut big = b"\x1b]52;c;".to_vec();
        big.resize(MAX_PAYLOAD + 10, b'A');
        big.push(BEL);
        let events = scan(&[&big]);
        assert!(events.iter().all(|e| matches!(e, Owned::Output(_))));
        let joined: Vec<u8> = events
            .into_iter()
            .flat_map(|e| match e {
                Owned::Output(b) => b,
                Owned::Osc(_) => unreachable!(),
            })
            .collect();
        assert_eq!(joined, big);
    }

    #[test]
    fn number_is_the_part_before_the_first_semicolon() {
        assert_eq!(number(b"777;notify;a;b"), b"777");
        assert_eq!(number(b"112"), b"112");
        assert_eq!(number(b""), b"");
    }
}
