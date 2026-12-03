//! Message framing for the stdio transport.
//!
//! The MCP stdio transport delimits JSON-RPC messages with newlines: one
//! message per line. For clients that frame messages the way the Language
//! Server Protocol does, a message may instead be `Content-Length` framed: a
//! block of `Name: value` header lines holding `Content-Length: <bytes>`, a
//! blank line, then exactly that many bytes of JSON. The framing is detected
//! per message: a message whose first line is a header line is framed, any
//! other line is a JSON message. Each reply uses the framing of the request
//! it answers, and a message the server starts (a notification, a request)
//! the framing last seen from the client, which is newline-delimited until
//! the first message arrives.
//!
//! Input that is not a message is answered with an error that has no id,
//! written before any further input is decoded, so a stalled stdout holds
//! stdin back: a `Parse error` for a line or framed body that is not JSON,
//! an `Invalid request` for JSON that is not a JSON-RPC message. In a framed
//! stream, bytes that are not JSON may be a frame whose `Content-Length`
//! was wrong: too long, so that the frames after it were swallowed as its
//! body, or too short, so that its tail sits in front of the next header.
//! When a `Content-Length` header line starts inside such bytes, or the
//! end of a framed body cuts the start of one short, decoding resumes
//! there and only the bytes before it are dropped, provided a usable
//! header block follows; else those bytes are dropped too.
//!
//! Each request is tracked until its reply or cancellation, for the framing
//! its reply must use. At most [`MAX_REQUESTS_IN_FLIGHT`] requests are
//! passed on whose reply is not yet written: the next one waits, decoded
//! but not passed on, until a reply is written or a request cancelled, and
//! so do the requests behind it, in order, up to [`MAX_HELD_BYTES`] of
//! them. They are held back rather than answered with an error: a client
//! that sends its requests in one go would otherwise get errors for no
//! more than writing faster than the replies can be written. What is not
//! a request is passed on all the same, from behind the requests held
//! back too: no reply answers it, and a cancellation is how a client
//! frees a place. The cancellation of a request still held back drops
//! it: it is never passed on, and not answered.
//!
//! The string ids of the requests awaiting a reply are held to
//! [`MAX_OUTSTANDING_ID_BYTES`] between them. A request that would exceed
//! that is not passed on but answered with a `Server busy` error (code
//! -32000), with its id and in its framing, before any further input is
//! decoded. A request whose id is already awaiting a reply is answered the
//! same way with a `Duplicate request id` error (code -32600, an invalid
//! request): it takes no room, and the request it repeats keeps its
//! framing. The id is free again once that request is answered or
//! cancelled; for a request cancelled under a [`Budget`], once its reply
//! has come back (see below).
//!
//! A stdout the client does not read so holds little. A reply is encoded
//! only when it is its turn to be written, so one reply's frame exists at
//! a time (beside at most one error reply of the transport's own), and
//! what waits behind it are the results of at most
//! [`MAX_REQUESTS_IN_FLIGHT`] requests, held under a [`Budget`] to
//! [`MAX_RESULT_BYTES`] between those their handlers have returned (see
//! below). A reply that would be longer than
//! [`MAX_MESSAGE_BYTES`], the limit on an incoming message, is not encoded
//! past that: an `Internal error` (code -32603) with its id is written in
//! its place, and any other message that long is not sent. The newline
//! that ends a line counts toward the limit, as it does where the line is
//! read, so the JSON of a line may be one byte shorter than a framed
//! body. With stdout stalled, requests stop being passed on, stdin stops
//! being read once [`MAX_HELD_BYTES`] of requests are held back and
//! [`MAX_READ_AHEAD_BYTES`] more of it are buffered, and the client's
//! writes block until it reads again. No more than that much is read of
//! a message while every place is taken either, before any request is
//! held back: it may be a request, and one of any length would else be
//! read whole with no place to go to. It is read on once a place is
//! free.
//!
//! Given a [`Budget`] ([`StdioTransport::with_budget`]), the transport also
//! takes a place under it for each request it passes on, and answers a
//! request it finds no place for with a `Server busy` error the same way,
//! before any further input is decoded. The place rides on the request to its
//! handler, which holds it until it finishes, and the transport holds it
//! until the request's reply is written, so a reply waiting on stdout keeps
//! its place; see [`crate::handler_budget`]. A request's cancellation is
//! not passed on then: the transport cancels the request through its place,
//! and keeps that place until the reply comes back from the handler, then
//! drops the reply unwritten. (The service so never hears of cancellations
//! as notifications; its handlers see their token cancelled, as rmcp would
//! have done.) So a cancelled request
//! whose handler runs on, or whose reply is on its way back, keeps its
//! place too, and its id counts as awaiting a reply until then, toward
//! [`MAX_OUTSTANDING_ID_BYTES`] as well: a request repeating it is answered
//! with a `Duplicate request id` error, as the reply to come could not be
//! told from the repeat's. The place carries the bytes the handler took
//! for the result it returned, under the budget's [`MAX_RESULT_BYTES`] for
//! all such results, so they are kept for as long as the place is: until
//! the reply is written or, for a cancelled request, has come back and is
//! dropped. A cancellation so gives back the request's place among the
//! [`MAX_REQUESTS_IN_FLIGHT`] at once, but never the bytes of a result its
//! handler had already returned.
//!
//! A frame that is started is finished, whatever becomes of the `send`
//! that started it. A `send` dropped part way through its frame hands the
//! writer, with the frame and the places of the request it answers, to a
//! task that writes the rest: the client gets the whole reply as it reads,
//! with no other send and no further input to resume it, and the places
//! are given back only then. The task has the writer from the send, which
//! never let go of it, so there is at most one, and no frame starts until
//! it ends: once the frame is written, the write fails, or the transport
//! is closed or dropped. A `send` dropped before its frame is started
//! sends nothing.
//!
//! Closing the transport gives up the replies still being written, or
//! waiting to be: rmcp closes it once it has stopped waiting for them, and
//! a reply stuck on a stdout the client no longer reads must not hold the
//! transport, and the places of the replies behind it, open.
//!
//! While it waits on stdout, for a place once the requests held back are
//! at their bound or to write a reply of its own, `receive` still reads up
//! to [`MAX_READ_AHEAD_BYTES`] of input, without decoding it, so that it
//! sees the input end if it ends within that; input past it stays unread,
//! and so does its end, until stdout moves. Once the input has ended, the
//! transport waits on stdout only while stdout takes bytes: when it has
//! taken none for [`EOF_STDOUT_GRACE`], whether the client is not reading
//! or no handler has had a reply to write in that time, it reports the end
//! of the stream, dropping the requests it holds back and the input it has
//! not decoded, and the session shuts down as on any end of input. A
//! client that starts reading late, or reads slowly, so still has its
//! requests passed on; one that does not read is given up on. The end is
//! reported as soon as all of the input is passed on: rmcp then gives the
//! replies still to come or to be written a fixed time of its own.
//!
//! A line longer than [`MAX_MESSAGE_BYTES`], newline included, is dropped
//! and logged, and so is a framed body longer than that: no more of it is
//! buffered than the limit (none of a framed body past what arrived with
//! its headers), the rest is skipped as it arrives, and the frame after it
//! is read as usual. Each such message is answered once it has ended,
//! before any further input is decoded, with an `Invalid request` error
//! (code -32600), `Message too large`, in its framing: with its id when the
//! message is a request whose id can be read from it, else without one.
//! The id is read from the bytes as they pass, not parsed: the top level
//! of the JSON object is followed and only the `id` value's bytes are kept,
//! at most [`MAX_OUTSTANDING_ID_BYTES`] of them; see [`IdScan`]. A header
//! block that cannot be used leaves the end of the message
//! unknown, and the bytes after it cannot be told from its body: rather than
//! guess, the transport answers with a `Parse error` and closes the stream,
//! reporting its end once the requests held back are passed on.
//! That is a block (or a line of one) longer than [`MAX_HEADER_BYTES`], a
//! header line that starts with whitespace, a line that is not a header, or
//! a block without a usable `Content-Length`: missing, repeated, or not a
//! byte count, which is ASCII digits with at most spaces or tabs around them.
//!
//! [`MAX_RESULT_BYTES`]: crate::handler_budget::MAX_RESULT_BYTES

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::io;
use std::ops::Range;
use std::sync::{Arc, PoisonError};
use std::time::Duration;

use rmcp::model::{
    ClientJsonRpcMessage, ClientNotification, ErrorCode, ErrorData, GetExtensions, JsonRpcMessage,
    RequestId, ServerJsonRpcMessage,
};
use rmcp::transport::Transport;
use rmcp::RoleServer;
use serde_json::error::Category;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{watch, Mutex, OwnedMutexGuard, OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;

use crate::handler_budget::{Admission, Budget, OVER_BUDGET};

/// Cap on one message: a line, newline included, or a framed body. It is
/// the cap `rmcp`'s own newline-delimited transport applies to what it
/// reads, so a client faces the same limit on either transport, and a reply
/// over it, which such a client could not read either, is answered with an
/// error instead.
pub(crate) const MAX_MESSAGE_BYTES: usize = rmcp::transport::async_rw::DEFAULT_MAX_LINE_LENGTH;

/// Cap on a header block, its blank line included, and so on each of its
/// lines. Headers carry a byte count and at most a content type, so this is
/// generous.
const MAX_HEADER_BYTES: usize = 8 * 1024;

/// Cap on the requests passed on whose reply is not yet written. At it,
/// `receive` passes no request on until a reply is written or a request
/// cancelled, so a stdout the client does not read holds at most this many
/// results, and as many handlers at most build one at a time. Far more
/// than a client runs at once in practice. A request cancelled under a
/// [`Budget`] gives its place here back at once, as no reply will be
/// written for it; its handler counts under the budget's own, larger cap
/// until it stops, and a result it has already returned stays counted
/// under the budget's bytes until it comes back to be dropped.
pub(crate) const MAX_REQUESTS_IN_FLIGHT: usize = 32;

/// Cap on the string ids of the requests awaiting a reply, in bytes between
/// them, as an id may be as long as a message. Ids are short in practice:
/// this holds a UUID for every request that can await a reply, cancelled
/// ones under a [`Budget`] included, with room to spare.
const MAX_OUTSTANDING_ID_BYTES: usize = 64 * 1024;

/// Cap on the requests held back for a place under
/// [`MAX_REQUESTS_IN_FLIGHT`], in the bytes they took on the stream between
/// them; the request that reaches it is still held. Up to it, the input
/// behind a request held back is decoded, so that what is not a request, a
/// cancellation above all, is not stuck behind one. A message is decoded
/// there only once it is whole within [`MAX_READ_AHEAD_BYTES`]: a longer
/// one waits, with what is behind it, until no request is held back and a
/// place is free.
const MAX_HELD_BYTES: usize = 64 * 1024;

/// Input `receive` reads on while it waits for a place under
/// [`MAX_REQUESTS_IN_FLIGHT`] or to write a reply of its own, so that it
/// still sees the input end. With the requests held back at
/// [`MAX_HELD_BYTES`], or a reply of its own unwritten, none of it is
/// decoded. It is also all that is read of a message while every place is
/// taken, whether or not a request is held back yet: the message may be a
/// request, which would else be read whole, whatever its length, and held
/// back past [`MAX_HELD_BYTES`]. A message longer than this is read on
/// once a place is free, and passed on under that place if it is a
/// request.
const MAX_READ_AHEAD_BYTES: usize = 64 * 1024;

/// How long `receive` waits on a stdout that takes no bytes once stdin has
/// ended, whether the client is not reading or no handler has a reply to
/// write. The wait starts afresh whenever bytes are written, so a client
/// that starts reading late, or reads slowly, still has its requests
/// passed on; one that does not read is given up on after this.
const EOF_STDOUT_GRACE: Duration = Duration::from_secs(5);

/// Most bytes handed to the output stream in one write. tokio's stdout
/// takes all of a write into a buffer of its own at once, writes it out on
/// a thread, and takes the next write only once that one is out. One write
/// per frame would so show no progress until the client had read all of
/// the frame, and a client reading a large frame slowly would see
/// [`EOF_STDOUT_GRACE`] run out while it reads; in writes this small, each
/// part of the frame it reads counts. It is Linux's atomic pipe write size
/// (`PIPE_BUF`).
const MAX_WRITE_BYTES: usize = 4 * 1024;

/// The code of the error answering a request over the budget: one of the
/// codes JSON-RPC leaves to the server.
const SERVER_BUSY: ErrorCode = ErrorCode(-32000);

/// The name of the header that frames a message, with its colon, as
/// looked for in bytes that are not a message.
const CONTENT_LENGTH: &[u8] = b"content-length:";

/// UTF-8 byte order mark, which RFC 8259 lets a JSON parser ignore.
const UTF8_BOM: &[u8] = b"\xEF\xBB\xBF";

/// Why a header block cannot be used, as reported to the client.
const HEADERS_TOO_LONG: &str = "the header block is above the size limit";

/// How a JSON-RPC message is delimited on the stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Framing {
    /// One message per `\n`-terminated line.
    Ndjson,
    /// `Content-Length: <bytes>` (and any other headers), a blank line, the body.
    ContentLength,
}

/// MCP over a byte stream pair, in either framing; see the module docs.
pub struct StdioTransport<R, W> {
    read: BufReader<R>,
    /// Bytes read but not yet decoded.
    buf: Vec<u8>,
    /// How far `buf` is decoded.
    cursor: Cursor,
    /// A message longer than the limit, dropped from the stream as it
    /// arrives, until it is answered.
    skip: Option<Skip>,
    /// Bytes at the front of `buf` kept from a message that was dropped,
    /// from where the header of a frame seems to start; dropped too unless
    /// a usable header block decodes there. See `reject`.
    recovering: usize,
    write: Arc<Mutex<Writer<W>>>,
    /// A reply of the transport's own not yet written; see `write_pending`.
    pending: Option<Pending>,
    /// Whether the stream is closed at a frame whose end is unknown:
    /// `receive` reports its end once `pending` is written.
    closed: bool,
    /// Whether the end of the input has been read: `receive` reports it
    /// once what `buf` holds is passed on.
    eof: bool,
    /// The requests decoded while no place under [`MAX_REQUESTS_IN_FLIGHT`]
    /// was free, oldest first, each with its framing and the bytes it took
    /// on the stream, until one is; see `receive`.
    held: VecDeque<(ClientJsonRpcMessage, Framing, usize)>,
    /// What `held` counts toward [`MAX_HELD_BYTES`].
    held_bytes: usize,
    /// The places under [`MAX_REQUESTS_IN_FLIGHT`].
    window: Arc<Semaphore>,
    /// A place taken for the next request to be passed on.
    place: Option<OwnedSemaphorePermit>,
    /// The place of each request in `requests`, until its reply is written
    /// or it is cancelled.
    places: HashMap<RequestId, OwnedSemaphorePermit>,
    /// When stdout last took bytes, as the writer notes it.
    progress: Arc<Progress>,
    /// When `receive` first waited on stdout once stdin had ended, until
    /// that wait is over; see [`EOF_STDOUT_GRACE`].
    eof_wait_since: Option<Instant>,
    /// The framing of every request still awaiting its reply, oldest first.
    requests: VecDeque<(RequestId, Framing)>,
    /// What the ids in `requests` and `cancelled` count toward
    /// [`MAX_OUTSTANDING_ID_BYTES`].
    id_bytes: usize,
    /// The places requests are passed on under, if any; see `with_budget`.
    budget: Option<Budget>,
    /// The place of each request in `requests` taken under `budget`.
    admissions: HashMap<RequestId, Admission>,
    /// The place of each request cancelled while it held one, until its
    /// reply comes back to be dropped; see the module docs.
    cancelled: HashMap<RequestId, Admission>,
    /// Set by `close`, which gives up every reply still being written.
    closing: watch::Sender<bool>,
    last_seen: Framing,
}

/// A message longer than the limit: what `fill` drops of it from the stream
/// before buffering again, scanning it for its id on the way, until it has
/// ended and `receive` answers it.
#[derive(Debug)]
struct Skip {
    left: Left,
    framing: Framing,
    scan: IdScan,
}

/// What is left of a message longer than the limit.
#[derive(Debug, PartialEq, Eq)]
enum Left {
    /// The rest of a line, through its newline.
    Line,
    /// This many bytes of a framed body.
    Bytes(usize),
    /// Nothing: the message has ended, and is still to be answered.
    Done,
}

impl Skip {
    /// The message, `framing` framed, whose first bytes, `head`, are buffered
    /// and whose end is `left` on from them.
    fn new(framing: Framing, head: &[u8], left: Left) -> Self {
        let mut scan = IdScan::default();
        scan.feed(head);
        Self {
            left,
            framing,
            scan,
        }
    }

    /// Drop what of `chunk` belongs to the message, scanning it: where
    /// buffering resumes in `chunk`, if the message has ended by then.
    fn take(&mut self, chunk: &[u8]) -> Option<usize> {
        let end = match self.left {
            Left::Done => return Some(0),
            Left::Line => chunk
                .iter()
                .position(|byte| *byte == b'\n')
                .map(|newline| newline + 1),
            Left::Bytes(left) => (left <= chunk.len()).then_some(left),
        };
        self.scan.feed(&chunk[..end.unwrap_or(chunk.len())]);
        match (&mut self.left, end) {
            (left, Some(_)) => *left = Left::Done,
            (Left::Bytes(left), None) => *left -= chunk.len(),
            (_, None) => {}
        }
        end
    }
}

/// A reply the transport sends on its own behalf, until it is written.
enum Pending {
    /// Not handed to the writer yet.
    Queued(Vec<u8>),
    /// Handed to the writer, in flight there until written.
    Writing,
}

/// When the output stream last took bytes: what `receive` goes by once
/// stdin has ended; see [`EOF_STDOUT_GRACE`].
#[derive(Default)]
struct Progress(std::sync::Mutex<Option<Instant>>);

impl Progress {
    /// Note that the stream took bytes just now.
    fn note(&self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
    }

    fn last(&self) -> Option<Instant> {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The output stream, shared by `send` futures and `receive`, and the frame
/// being written to it.
struct Writer<W> {
    /// `None` once closed.
    stream: Option<W>,
    /// The frame being written and how much of it is, until it is written
    /// and flushed. A write of `receive`'s dropped part way (it is polled
    /// inside a `select!`) leaves it here, and every write finishes it
    /// before starting its own frame, so frames never interleave. A `send`
    /// dropped part way does not leave its frame to the next write, which
    /// may never come; see [`Started`].
    in_flight: Option<InFlight>,
    progress: Arc<Progress>,
}

struct InFlight {
    frame: Vec<u8>,
    written: usize,
}

impl<W: AsyncWrite + Unpin> Writer<W> {
    fn start(&mut self, frame: Vec<u8>) {
        debug_assert!(self.in_flight.is_none());
        self.in_flight = Some(InFlight { frame, written: 0 });
    }

    /// Write the rest of the frame in flight, if any, and flush, in writes
    /// of at most [`MAX_WRITE_BYTES`], each noted as progress. Each `write`
    /// either writes nothing or reports what it wrote, and `written` moves
    /// on with no await in between, so a dropped call neither repeats nor
    /// skips a byte: the next call carries on from where it stopped.
    async fn finish(&mut self) -> io::Result<()> {
        let stream = self.stream.as_mut().ok_or_else(closed)?;
        let Some(in_flight) = &mut self.in_flight else {
            return Ok(());
        };
        while in_flight.written < in_flight.frame.len() {
            let rest = &in_flight.frame[in_flight.written..];
            match stream
                .write(&rest[..rest.len().min(MAX_WRITE_BYTES)])
                .await?
            {
                0 => return Err(io::ErrorKind::WriteZero.into()),
                written => {
                    in_flight.written += written;
                    self.progress.note();
                }
            }
        }
        stream.flush().await?;
        self.progress.note();
        self.in_flight = None;
        Ok(())
    }
}

/// What a `send` holds for the request it answers until the reply is
/// written or given up: its places under the budget, which carries the
/// bytes of its result, and under [`MAX_REQUESTS_IN_FLIGHT`].
type Places = (Option<Admission>, Option<OwnedSemaphorePermit>);

/// A frame its `send` has started, with all the send holds to write it:
/// the writer, the request's places, and how it hears of the transport
/// closing. It is emptied once the frame is written or its write has
/// failed. Dropped before that, as the `send` was part way through the
/// frame, it hands them to a task that writes the rest. Nothing else
/// would: with no other send, and `receive` waiting on input, the rest of
/// the frame would stay unwritten however much of stdout the client read.
/// The writer goes from the send to the task without being let go of, so
/// no second such task can exist beside it, and it ends once the frame is
/// written, the write fails, or the transport is closed or dropped.
struct Started<W: AsyncWrite + Send + Unpin + 'static>(
    Option<(OwnedMutexGuard<Writer<W>>, watch::Receiver<bool>, Places)>,
);

impl<W: AsyncWrite + Send + Unpin + 'static> Started<W> {
    /// Write the frame to its end.
    async fn finish(mut self) -> io::Result<()> {
        let Some((writer, ..)) = &mut self.0 else {
            return Ok(());
        };
        let written = writer.finish().await;
        self.0 = None;
        written
    }
}

impl<W: AsyncWrite + Send + Unpin + 'static> Drop for Started<W> {
    fn drop(&mut self) {
        let Some((mut writer, mut closing, places)) = self.0.take() else {
            return;
        };
        // Given up with the send: the transport is closing, or there is no
        // runtime left to finish the frame on.
        if *closing.borrow() {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        runtime.spawn(async move {
            let _places = places;
            tokio::select! {
                biased;
                // A `send` can be dropped by whoever holds it. Nothing
                // holds this task, so it ends with the transport, closed
                // or just dropped.
                () = async {
                    let _ = closing.wait_for(|closing| *closing).await;
                } => {}
                written = writer.finish() => {
                    if let Err(error) = written {
                        tracing::error!("error finishing a reply whose send was dropped: {error}");
                    }
                }
            }
        });
    }
}

impl<R, W> StdioTransport<R, W>
where
    R: AsyncRead + Send + Unpin,
    W: AsyncWrite + Send + Unpin + 'static,
{
    pub fn new(read: R, write: W) -> Self {
        let progress = Arc::<Progress>::default();
        Self {
            read: BufReader::new(read),
            buf: Vec::new(),
            cursor: Cursor::START,
            skip: None,
            recovering: 0,
            write: Arc::new(Mutex::new(Writer {
                stream: Some(write),
                in_flight: None,
                progress: Arc::clone(&progress),
            })),
            pending: None,
            closed: false,
            eof: false,
            held: VecDeque::new(),
            held_bytes: 0,
            window: Arc::new(Semaphore::new(MAX_REQUESTS_IN_FLIGHT)),
            place: None,
            places: HashMap::new(),
            progress,
            eof_wait_since: None,
            requests: VecDeque::new(),
            id_bytes: 0,
            budget: None,
            admissions: HashMap::new(),
            cancelled: HashMap::new(),
            closing: watch::Sender::new(false),
            last_seen: Framing::Ndjson,
        }
    }

    /// Pass each request on under a place in `budget`, answering one that
    /// finds none with a `Server busy` error; see the module docs.
    pub(crate) fn with_budget(mut self, budget: Budget) -> Self {
        self.budget = Some(budget);
        self
    }

    /// Append the next chunk of `read` to `buf`, less what `skip` drops;
    /// `Ok(false)` at its end. It takes the fields it uses rather than
    /// `self`, so that it can wait alongside a write.
    ///
    /// `receive` is polled inside a `select!`, so this may be dropped at any
    /// await. `fill_buf` consumes nothing when dropped, and the copy and the
    /// `consume` after it have no await between them, so a cancelled read
    /// loses nothing.
    async fn fill(
        read: &mut BufReader<R>,
        skip: &mut Option<Skip>,
        buf: &mut Vec<u8>,
    ) -> io::Result<bool> {
        let taken = {
            let chunk = read.fill_buf().await?;
            if chunk.is_empty() {
                return Ok(false);
            }
            // Where buffering resumes in this chunk, if the skip ends in it.
            let resume = match skip {
                None => Some(0),
                Some(skip) => skip.take(chunk),
            };
            if let Some(from) = resume {
                buf.extend_from_slice(&chunk[from..]);
            }
            chunk.len()
        };
        read.consume(taken);
        Ok(true)
    }

    /// While `receive` waits on stdout: read on, decoding nothing, until
    /// `buf` holds [`MAX_READ_AHEAD_BYTES`] (plus at most one read's
    /// chunk), so that the end of the input is still seen; then, or once it
    /// is seen, wait for good. Cancel safe, as `fill` is.
    async fn read_ahead(
        read: &mut BufReader<R>,
        skip: &mut Option<Skip>,
        buf: &mut Vec<u8>,
        eof: &mut bool,
    ) -> io::Result<()> {
        if *eof || buf.len() >= MAX_READ_AHEAD_BYTES {
            return std::future::pending().await;
        }
        if !Self::fill(read, skip, buf).await? {
            *eof = true;
        }
        Ok(())
    }

    /// Once stdin has ended: wait until stdout has taken no bytes for
    /// [`EOF_STDOUT_GRACE`], counted from when the first such wait began
    /// (`since`) or from its last write, if later; at once if that time has
    /// come. Cancel safe: what it goes by is kept in `since` and `progress`.
    async fn stalled(since: &mut Option<Instant>, progress: &Progress) {
        let since = *since.get_or_insert_with(Instant::now);
        loop {
            let stalls_at =
                progress.last().map_or(since, |written| written.max(since)) + EOF_STDOUT_GRACE;
            if Instant::now() >= stalls_at {
                return;
            }
            tokio::time::sleep_until(stalls_at).await;
        }
    }

    /// Write the pending reply, after any frame in flight, and flush. The
    /// reply moves to the writer in the poll that marks it `Writing`, so a
    /// dropped call knows to wait for it rather than queue it again.
    async fn write_pending(
        pending: &mut Option<Pending>,
        write: &Mutex<Writer<W>>,
    ) -> io::Result<()> {
        if pending.is_none() {
            return Ok(());
        }
        let mut writer = write.lock().await;
        writer.finish().await?;
        if let Some(Pending::Queued(frame)) = pending.replace(Pending::Writing) {
            writer.start(frame);
        }
        writer.finish().await?;
        *pending = None;
        Ok(())
    }

    /// `write_pending`, reading ahead while it waits on stdout so that the
    /// end of the input is still seen: once it is, the write is given up
    /// when stdout has stalled (see `stalled`). Else a client that sent
    /// input the transport answers itself, stopped reading stdout and
    /// closed stdin would keep the session waiting on that write for good.
    /// `false` if the write failed or was given up. Cancel safe, as what it
    /// waits on is.
    async fn flush_pending(&mut self) -> bool {
        if self.pending.is_none() {
            return true;
        }
        loop {
            tokio::select! {
                biased;
                written = Self::write_pending(&mut self.pending, &self.write) => {
                    if let Err(error) = &written {
                        tracing::error!("error writing a reply: {error}");
                    }
                    self.eof_wait_since = None;
                    return written.is_ok();
                }
                read = Self::read_ahead(
                    &mut self.read,
                    &mut self.skip,
                    &mut self.buf,
                    &mut self.eof,
                ) => {
                    if let Err(error) = read {
                        tracing::error!("error reading the stream: {error}");
                        return false;
                    }
                }
                () = Self::stalled(&mut self.eof_wait_since, &self.progress), if self.eof => {
                    tracing::warn!(
                        "stdin ended and stdout took nothing for {EOF_STDOUT_GRACE:?}: \
                         ending the session with a reply of the transport's own unwritten"
                    );
                    return false;
                }
            }
        }
    }

    /// Take a place under [`MAX_REQUESTS_IN_FLIGHT`] for the next request
    /// to be passed on, if one is free; `true` if one is taken, now or
    /// before.
    fn take_place(&mut self) -> bool {
        if self.place.is_none() {
            self.place = Arc::clone(&self.window).try_acquire_owned().ok();
        }
        self.place.is_some()
    }

    /// Wait for a place, for the oldest request held back or for the
    /// message being read with every place taken, reading ahead
    /// meanwhile so that the end of the input is still seen: once it is,
    /// the wait is given up when stdout has stalled (see `stalled`), as
    /// then no reply is written that would free a place. With `or_input`,
    /// the wait is also over once more input is read, for `receive` to
    /// decode. `false` if it was given up, or the input failed. Cancel
    /// safe: a place is kept in `place` in the poll that takes it.
    async fn wait_for_place(&mut self, or_input: bool) -> bool {
        loop {
            if self.take_place() {
                self.eof_wait_since = None;
                return true;
            }
            tokio::select! {
                biased;
                place = Arc::clone(&self.window).acquire_owned() => match place {
                    Ok(place) => self.place = Some(place),
                    // The places are never closed.
                    Err(_) => return false,
                },
                read = Self::read_ahead(
                    &mut self.read,
                    &mut self.skip,
                    &mut self.buf,
                    &mut self.eof,
                ) => {
                    if let Err(error) = read {
                        tracing::error!("error reading the stream: {error}");
                        return false;
                    }
                    if or_input {
                        return true;
                    }
                }
                () = Self::stalled(&mut self.eof_wait_since, &self.progress), if self.eof => {
                    tracing::warn!(
                        held = self.held.len(),
                        unread_bytes = self.buf.len(),
                        "stdin ended and stdout took nothing for {EOF_STDOUT_GRACE:?}: \
                         ending the session without the requests held back"
                    );
                    return false;
                }
            }
        }
    }

    /// Queue an error reply: with no id, for input that is not a message, or
    /// with the id of a request the transport answers itself. The one before
    /// it was written before that input was decoded, so there is never more
    /// than one.
    fn fail(&mut self, framing: Framing, error: ErrorData, id: Option<RequestId>) {
        debug_assert!(self.pending.is_none());
        match encode(&ServerJsonRpcMessage::error(error, id), framing) {
            Ok(frame) => self.pending = Some(Pending::Queued(frame)),
            Err(error) => tracing::error!("cannot encode an error reply: {error}"),
        }
    }

    /// Answer a message longer than the limit, now that it has ended, with
    /// its id if it is a request whose id was read; see the module docs.
    fn answer_too_large(&mut self, skip: Skip) {
        let id = skip.scan.request_id();
        tracing::debug!(
            ?id,
            "answering a message longer than the limit with an error"
        );
        let too_large = ErrorData::invalid_request("Message too large", Some(too_large().into()));
        self.fail(skip.framing, too_large, id);
        self.last_seen = skip.framing;
    }

    /// Drop a message that does not parse, answering it with an error; see
    /// the module docs.
    fn reject(
        &mut self,
        body: Range<usize>,
        end: usize,
        framing: Framing,
        error: serde_json::Error,
    ) {
        let (framing, drop, error) = match error.classify() {
            // Not JSON. A framed stream stays framed through it, and the bytes
            // may hold the header of the frame after one whose declared length
            // was wrong, whole or cut short by their end: decoding resumes at
            // that header, and the bytes kept from there are dropped too unless
            // a usable header block decodes; see `recovering`.
            Category::Syntax | Category::Eof => {
                tracing::debug!("dropping input that is not JSON: {error}");
                let framing = if self.last_seen == Framing::ContentLength {
                    Framing::ContentLength
                } else {
                    framing
                };
                let resume = match framing {
                    Framing::ContentLength => header_start(&self.buf[body.clone()]),
                    Framing::Ndjson => None,
                };
                let drop = resume.map_or(end, |at| body.start + at);
                (framing, drop, parse_error(error.to_string()))
            }
            // JSON, but not a JSON-RPC message.
            Category::Data | Category::Io => {
                tracing::debug!("answering a message that is not JSON-RPC: {error}");
                let invalid = ErrorData::invalid_request("Invalid request", None);
                (framing, end, invalid)
            }
        };
        self.fail(framing, error, None);
        self.buf.drain(..drop);
        self.recovering = end - drop;
        self.last_seen = framing;
    }

    /// Remember the framing of a request, and forget a cancelled one: it is
    /// never answered. `false` for a message that is not passed on: a
    /// request answered here, which is one over the budget or one whose id
    /// is already awaiting a reply; the cancellation of a request still
    /// held back, which is dropped with it; or, under a budget, the
    /// cancellation of a request, which is cancelled here instead. JSON-RPC
    /// 2.0 wants an id unique among those awaiting a reply, so the repeat
    /// is an invalid request (code -32600) rather than a busy server's; it
    /// takes no room in the budget, and the request it repeats keeps its
    /// framing. A request passed on takes the place `receive` took for it;
    /// one answered here leaves it for the next.
    fn track(&mut self, message: &mut ClientJsonRpcMessage, framing: Framing) -> bool {
        match message {
            JsonRpcMessage::Request(request) => {
                let repeat = self.requests.iter().any(|(id, _)| *id == request.id)
                    || self.cancelled.contains_key(&request.id);
                if repeat {
                    tracing::debug!(
                        "answering a request whose id is already awaiting a reply with an error"
                    );
                    let duplicate = ErrorData::invalid_request("Duplicate request id", None);
                    self.fail(framing, duplicate, Some(request.id.clone()));
                    return false;
                }
                let bytes = id_bytes(&request.id);
                if self.id_bytes + bytes > MAX_OUTSTANDING_ID_BYTES {
                    let reason =
                        "the ids of the requests awaiting a reply are above the size limit";
                    tracing::warn!(
                        outstanding = self.requests.len(),
                        id_bytes = self.id_bytes,
                        "answering a request over the budget with an error: {reason}"
                    );
                    let busy = ErrorData::new(SERVER_BUSY, "Server busy", Some(reason.into()));
                    self.fail(framing, busy, Some(request.id.clone()));
                    return false;
                }
                let admission = match &self.budget {
                    None => None,
                    Some(budget) => {
                        let Some(admission) = budget.admit() else {
                            tracing::warn!(
                                "answering a request over the cap on running handlers with an error"
                            );
                            let busy = ErrorData::new(
                                SERVER_BUSY,
                                "Server busy",
                                Some(OVER_BUDGET.into()),
                            );
                            self.fail(framing, busy, Some(request.id.clone()));
                            return false;
                        };
                        Some(admission)
                    }
                };
                if let Some(admission) = admission {
                    request.request.extensions_mut().insert(admission.clone());
                    self.admissions.insert(request.id.clone(), admission);
                }
                if let Some(place) = self.place.take() {
                    self.places.insert(request.id.clone(), place);
                }
                self.id_bytes += bytes;
                self.requests.push_back((request.id.clone(), framing));
            }
            JsonRpcMessage::Notification(notification) => {
                if let ClientNotification::CancelledNotification(cancelled) =
                    &notification.notification
                {
                    if let Some(id) = &cancelled.params.request_id {
                        if self.untrack(id).is_none() && self.unhold(id) {
                            // It was never passed on: there is nothing to
                            // cancel, and no reply to come.
                            tracing::debug!("dropping a request cancelled while it was held back");
                            return false;
                        }
                        // No reply will be written for it.
                        self.places.remove(id);
                        // rmcp would drop the reply of a request it saw
                        // cancelled where the place could not follow it: the
                        // place is kept here until the reply comes back.
                        if let Some(admission) = self.admissions.remove(id) {
                            admission.cancel();
                            // Its id is still held, so its bytes still count.
                            self.id_bytes += id_bytes(id);
                            self.cancelled.insert(id.clone(), admission);
                        }
                        // Under a budget, every request rmcp could cancel
                        // holds a place here until its reply comes back, so
                        // passing the cancellation on would only start a
                        // task for it.
                        return self.budget.is_none();
                    }
                }
            }
            JsonRpcMessage::Response(_) | JsonRpcMessage::Error(_) => {}
        }
        true
    }

    /// The framing of the request `id`, forgetting it.
    fn untrack(&mut self, id: &RequestId) -> Option<Framing> {
        let at = self
            .requests
            .iter()
            .position(|(tracked, _)| tracked == id)?;
        self.id_bytes -= id_bytes(id);
        self.requests.remove(at).map(|(_, framing)| framing)
    }

    /// Forget the oldest request held back with the id `id`, if there is
    /// one: `true` if so.
    fn unhold(&mut self, id: &RequestId) -> bool {
        let Some(at) = self.held.iter().position(
            |(held, ..)| matches!(held, JsonRpcMessage::Request(request) if request.id == *id),
        ) else {
            return false;
        };
        if let Some((.., bytes)) = self.held.remove(at) {
            self.held_bytes -= bytes;
        }
        true
    }
}

impl<R, W> Transport<RoleServer> for StdioTransport<R, W>
where
    R: AsyncRead + Send + Unpin,
    W: AsyncWrite + Send + Unpin + 'static,
{
    type Error = io::Error;

    fn send(
        &mut self,
        item: ServerJsonRpcMessage,
    ) -> impl Future<Output = io::Result<()>> + Send + 'static {
        let id = reply_id(&item);
        // The reply to a request cancelled under a place is dropped, and the
        // place with it.
        let discarded = id.and_then(|id| Some((id, self.cancelled.remove(id)?)));
        let (framing, admission, place) = match discarded {
            Some((id, admission)) => {
                tracing::debug!("dropping the reply to a cancelled request");
                self.id_bytes -= id_bytes(id);
                (None, Some(admission), None)
            }
            None => {
                let answered = id.and_then(|id| self.untrack(id));
                // The request keeps its places, under the budget and under
                // `MAX_REQUESTS_IN_FLIGHT`, until its reply is written, so
                // replies waiting on stdout are bounded too.
                let admission = id.and_then(|id| self.admissions.remove(id));
                let place = id.and_then(|id| self.places.remove(id));
                (Some(answered.unwrap_or(self.last_seen)), admission, place)
            }
        };
        let write = Arc::clone(&self.write);
        let closing = self.closing.subscribe();
        async move {
            // Kept until the reply is written or given up: by this future,
            // then by `Started` once its frame is.
            let places: Places = (admission, place);
            let Some(framing) = framing else {
                return Ok(());
            };
            let closed_first = closed_by(closing.clone());
            tokio::select! {
                biased;
                () = closed_first => Err(closed()),
                written = async {
                    let mut writer = write.lock_owned().await;
                    writer.finish().await?;
                    // Encoded only now that it is its turn, so no more than
                    // one frame ever waits on stdout; what waits behind it
                    // are results.
                    let frame = encode_reply(item, framing)?;
                    writer.start(frame);
                    // From here the frame is finished even if this future
                    // is dropped.
                    Started(Some((writer, closing, places))).finish().await
                } => written,
            }
        }
    }

    async fn receive(&mut self) -> Option<ClientJsonRpcMessage> {
        loop {
            if !self.flush_pending().await {
                return None;
            }
            // A message longer than the limit that has ended is answered
            // before what follows it is decoded.
            if matches!(&self.skip, Some(skip) if skip.left == Left::Done) {
                if let Some(skip) = self.skip.take() {
                    self.answer_too_large(skip);
                }
                continue;
            }
            // The oldest request held back goes first, once a place is
            // free. It is taken with no await before it is passed on: a
            // call dropped while it waited left the request held.
            if !self.held.is_empty() && self.take_place() {
                self.eof_wait_since = None;
                let (mut message, framing, bytes) = self.held.pop_front()?;
                self.held_bytes -= bytes;
                if self.track(&mut message, framing) {
                    return Some(message);
                }
                continue;
            }
            // Nothing more is decoded: the stream is closed, or the requests
            // held back take all the room they may.
            if self.closed || self.held_bytes >= MAX_HELD_BYTES {
                if self.held.is_empty() {
                    return None;
                }
                if !self.wait_for_place(false).await {
                    return None;
                }
                continue;
            }
            let decoded = decode(&self.buf, self.cursor);
            if self.recovering > 0 {
                match decoded {
                    Decoded::Incomplete(_) => {}
                    Decoded::Message {
                        framing: Framing::ContentLength,
                        ..
                    }
                    | Decoded::OversizedBody { .. } => self.recovering = 0,
                    _ => {
                        // No usable header block: the bytes kept belonged to
                        // the dropped message after all.
                        tracing::debug!("dropping input kept as a possible header");
                        self.buf.drain(..self.recovering);
                        self.recovering = 0;
                        self.cursor = Cursor::START;
                        continue;
                    }
                }
            }
            match decoded {
                Decoded::Message { body, end, framing } => {
                    self.cursor = Cursor::START;
                    match parse(&self.buf[body.clone()]) {
                        Ok(mut message) => {
                            self.buf.drain(..end);
                            self.last_seen = framing;
                            if matches!(message, JsonRpcMessage::Request(_))
                                && (!self.held.is_empty() || !self.take_place())
                            {
                                // No place is free, or older requests wait
                                // for one: this one waits behind them, and
                                // the input behind it is decoded for what
                                // is not a request.
                                self.held_bytes += end;
                                self.held.push_back((message, framing, end));
                                continue;
                            }
                            if self.track(&mut message, framing) {
                                return Some(message);
                            }
                        }
                        Err(error) => self.reject(body, end, framing, error),
                    }
                }
                Decoded::Blank(len) => {
                    self.buf.drain(..len);
                    self.cursor = Cursor::START;
                }
                Decoded::OversizedLine { end } => {
                    tracing::error!(
                        max_bytes = MAX_MESSAGE_BYTES,
                        "dropping a line longer than the limit"
                    );
                    let (buffered, left) = match end {
                        Some(end) => (end, Left::Done),
                        None => (self.buf.len(), Left::Line),
                    };
                    let skip = Skip::new(Framing::Ndjson, &self.buf[..buffered], left);
                    self.skip = Some(skip);
                    self.buf.drain(..buffered);
                    self.cursor = Cursor::START;
                }
                Decoded::OversizedBody { start, len } => {
                    tracing::error!(
                        max_bytes = MAX_MESSAGE_BYTES,
                        "skipping a framed body longer than the limit"
                    );
                    let buffered = len.min(self.buf.len() - start);
                    let left = match len - buffered {
                        0 => Left::Done,
                        left => Left::Bytes(left),
                    };
                    let body = &self.buf[start..start + buffered];
                    self.skip = Some(Skip::new(Framing::ContentLength, body, left));
                    self.buf.drain(..start + buffered);
                    self.cursor = Cursor::START;
                }
                Decoded::Malformed(reason) => {
                    tracing::error!(
                        "closing the stream at a header block that cannot be used: {reason}"
                    );
                    self.fail(Framing::ContentLength, parse_error(reason), None);
                    self.closed = true;
                }
                Decoded::Incomplete(cursor) => {
                    self.cursor = cursor;
                    // With requests held back, or with every place taken,
                    // when the message being read may be a request with no
                    // place to go to, no more than the read-ahead is read:
                    // more input, or a place, whichever comes first. A
                    // message longer than the read-ahead is so read on
                    // only once a place is free. Only `receive` takes
                    // places, so one free here is still free when the
                    // message is whole.
                    let full = self.place.is_none() && self.window.available_permits() == 0;
                    if !self.held.is_empty() || (full && !self.eof) {
                        if !self.wait_for_place(true).await {
                            return None;
                        }
                        continue;
                    }
                    if self.eof {
                        return None;
                    }
                    match Self::fill(&mut self.read, &mut self.skip, &mut self.buf).await {
                        Ok(true) => {}
                        Ok(false) => self.eof = true,
                        Err(error) => {
                            tracing::error!("error reading the stream: {error}");
                            return None;
                        }
                    }
                }
            }
        }
    }

    async fn close(&mut self) -> io::Result<()> {
        // Every reply still written, or waiting for the writer, gives up:
        // the one holding the writer lets go of it, so the stream can be
        // dropped however long the client leaves stdout unread.
        self.closing.send_replace(true);
        drop(self.write.lock().await.stream.take());
        self.admissions.clear();
        self.places.clear();
        for (id, _) in self.cancelled.drain() {
            self.id_bytes -= id_bytes(&id);
        }
        Ok(())
    }
}

fn closed() -> io::Error {
    io::Error::new(io::ErrorKind::NotConnected, "Transport is closed")
}

/// Once `closing` turns true; never if the transport is dropped unclosed.
async fn closed_by(mut closing: watch::Receiver<bool>) {
    if closing.wait_for(|closing| *closing).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// A `Parse error`, with why as its `data`.
fn parse_error(reason: impl Into<String>) -> ErrorData {
    ErrorData::parse_error(
        "Parse error",
        Some(serde_json::Value::String(reason.into())),
    )
}

/// Why a message longer than [`MAX_MESSAGE_BYTES`] is answered with an
/// error, as reported to the client: the limit, and how it is counted.
fn too_large() -> String {
    format!(
        "the message is above the size limit of {MAX_MESSAGE_BYTES} bytes (16 MiB): a line, its \
         newline included, or a framed body"
    )
}

/// How long a key of the top-level object is kept while it is read: one
/// byte past the longest spelling of `method`, the longest key looked for,
/// with every character escaped (`\u006d`), so that a longer key is not
/// taken for it.
const SCANNED_KEY_BYTES: usize = 6 * "method".len() + 1;

/// The id of a request, read from its bytes as they pass rather than
/// parsed, for a message too long to be parsed. Only the top level of a
/// JSON object is followed: the keys of its members, and the bytes of the
/// value of its `id`, at most [`MAX_OUTSTANDING_ID_BYTES`] of them (an id
/// longer than that is not read). Nested values are walked past, their
/// strings and escapes included, without keeping any of them, so a key or
/// a `"` inside one is never taken for the object's own. The scan stops at
/// the end of the object, or at the first byte that cannot be part of it
/// there; an id read before that still counts.
#[derive(Debug, Default)]
struct IdScan {
    at: Scan,
    /// How deep the scan is inside the value of a member, in objects and
    /// arrays: 0 at the top level.
    depth: usize,
    in_string: bool,
    escaped: bool,
    /// The key of the member being read, as written (escapes and all), up
    /// to [`SCANNED_KEY_BYTES`].
    key: Vec<u8>,
    /// The member whose key was read last.
    member: Member,
    /// The bytes of the `id` value being read, while they fit.
    value: Option<Vec<u8>>,
    /// The bytes of the `id` value, once read.
    id: Option<Vec<u8>>,
    /// Whether the object has a `method`, as a request does.
    method: bool,
}

/// A member of the top-level object, by its key once decoded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Member {
    Id,
    Method,
    #[default]
    Other,
}

impl Member {
    /// The member named by `key`, a key's bytes as written between its
    /// quotes: decoded first, so an escaped key (`"\u0069d"`) names the
    /// same member as a plain one.
    fn of(key: &[u8]) -> Self {
        if key.len() >= SCANNED_KEY_BYTES {
            return Self::Other;
        }
        let decoded;
        let name = if key.contains(&b'\\') {
            let mut quoted = Vec::with_capacity(key.len() + 2);
            quoted.push(b'"');
            quoted.extend_from_slice(key);
            quoted.push(b'"');
            match serde_json::from_slice::<String>(&quoted) {
                Ok(name) => {
                    decoded = name;
                    decoded.as_bytes()
                }
                Err(_) => return Self::Other,
            }
        } else {
            key
        };
        match name {
            b"id" => Self::Id,
            b"method" => Self::Method,
            _ => Self::Other,
        }
    }
}

/// Where an [`IdScan`] stands in the top-level object.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Scan {
    /// Before the object.
    #[default]
    Start,
    /// Where a key, or the end of the object, is next.
    Key,
    /// In a key.
    InKey,
    /// After a key, before its colon.
    Colon,
    /// Before a member's value.
    Value,
    /// In a member's value.
    InValue,
    /// After a member's value, before a comma or the end of the object.
    Comma,
    /// Past the end of the object, or at a byte it cannot hold.
    Stopped,
}

impl IdScan {
    fn feed(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            if self.at == Scan::Stopped {
                return;
            }
            self.step(byte);
        }
    }

    fn step(&mut self, byte: u8) {
        if self.in_string {
            if self.escaped {
                self.escaped = false;
            } else if byte == b'\\' {
                self.escaped = true;
            } else if byte == b'"' {
                self.in_string = false;
            }
            match self.at {
                Scan::InKey if self.in_string => {
                    if self.key.len() < SCANNED_KEY_BYTES {
                        self.key.push(byte);
                    }
                }
                Scan::InKey => {
                    self.member = Member::of(&self.key);
                    self.method |= self.member == Member::Method;
                    self.at = Scan::Colon;
                }
                Scan::InValue if self.depth == 0 => {
                    self.keep(byte);
                    if !self.in_string {
                        self.end_value(Scan::Comma);
                    }
                }
                _ => {}
            }
            return;
        }
        let space = matches!(byte, b' ' | b'\t' | b'\n' | b'\r');
        self.at = match (self.at, byte) {
            (Scan::Start, b'{') => Scan::Key,
            (Scan::Start, _) if space || UTF8_BOM.contains(&byte) => Scan::Start,
            (Scan::Key, b'"') => {
                self.in_string = true;
                self.key.clear();
                Scan::InKey
            }
            (Scan::Key | Scan::Comma, b'}') => Scan::Stopped,
            (Scan::Comma, b',') => Scan::Key,
            (Scan::Colon, b':') => Scan::Value,
            (Scan::Key | Scan::Colon | Scan::Value | Scan::Comma, _) if space => self.at,
            (Scan::Value, b'{' | b'[') => {
                self.depth = 1;
                Scan::InValue
            }
            (Scan::Value, b'}' | b']' | b',' | b':') => Scan::Stopped,
            (Scan::Value, _) => {
                self.in_string = byte == b'"';
                self.value = (self.member == Member::Id).then(Vec::new);
                self.keep(byte);
                Scan::InValue
            }
            (Scan::InValue, _) if self.depth > 0 => {
                match byte {
                    b'"' => self.in_string = true,
                    b'{' | b'[' => self.depth += 1,
                    b'}' | b']' => self.depth -= 1,
                    _ => {}
                }
                if self.depth == 0 {
                    Scan::Comma
                } else {
                    Scan::InValue
                }
            }
            // The end of a number or a literal at the top level.
            (Scan::InValue, b',') => self.end_value(Scan::Key),
            (Scan::InValue, b'}') => self.end_value(Scan::Stopped),
            (Scan::InValue, _) if space => self.end_value(Scan::Comma),
            (Scan::InValue, _) => {
                self.keep(byte);
                Scan::InValue
            }
            _ => Scan::Stopped,
        };
    }

    /// Keep `byte` of the `id` value, unless it is too long to be read.
    fn keep(&mut self, byte: u8) {
        if let Some(value) = &mut self.value {
            if value.len() < MAX_OUTSTANDING_ID_BYTES {
                value.push(byte);
            } else {
                self.value = None;
            }
        }
    }

    /// The value just read is whole: it is the id if it was `id`'s.
    fn end_value(&mut self, next: Scan) -> Scan {
        if let Some(value) = self.value.take() {
            self.id = Some(value);
        }
        self.at = next;
        next
    }

    /// The id read, if the message is a request (it has a `method`) and its
    /// `id` is a number or a string.
    fn request_id(&self) -> Option<RequestId> {
        if !self.method {
            return None;
        }
        serde_json::from_slice(self.id.as_deref()?).ok()
    }
}

/// Where decoding stands in `buf`, kept across reads so that a message
/// arriving in pieces is not rescanned from its start on every read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cursor {
    /// At the start of a message; the first `scanned` bytes hold no newline.
    Line { scanned: usize },
    /// In a header block: the next line starts at `at`, the bytes from there
    /// to `scanned` hold no newline, and the `Content-Length` seen so far.
    Headers {
        at: usize,
        scanned: usize,
        length: Option<usize>,
    },
    /// After a header block: `len` bytes of body from `start`.
    Body { start: usize, len: usize },
}

impl Cursor {
    const START: Self = Cursor::Line { scanned: 0 };
}

/// What the front of the buffer holds.
#[derive(Debug, PartialEq, Eq)]
enum Decoded {
    /// A whole message: its body, where its frame ends, and how it was framed.
    Message {
        body: Range<usize>,
        end: usize,
        framing: Framing,
    },
    /// Blank lines between messages.
    Blank(usize),
    /// A line longer than [`MAX_MESSAGE_BYTES`], ending at `end` once its
    /// newline has arrived.
    OversizedLine { end: Option<usize> },
    /// A framed body longer than [`MAX_MESSAGE_BYTES`]: `len` bytes from `start`.
    OversizedBody { start: usize, len: usize },
    /// A header block that cannot be used, so where the message ends is unknown.
    Malformed(&'static str),
    /// Nothing complete yet; decoding resumes from the cursor.
    Incomplete(Cursor),
}

/// What the front of `buf` holds, decoding on from `cursor`.
fn decode(buf: &[u8], cursor: Cursor) -> Decoded {
    let (mut at, mut scanned, mut length) = match cursor {
        Cursor::Line { scanned } => {
            let blank = blank_lines(buf);
            if blank > 0 {
                return Decoded::Blank(blank);
            }
            let Some((text_end, next)) = line_end(buf, 0, scanned) else {
                // A header line is told from its first bytes, and is held to
                // the header cap rather than the line cap: checked once, on
                // the read that takes the line past it.
                if scanned <= MAX_HEADER_BYTES
                    && buf.len() > MAX_HEADER_BYTES
                    && header_like(&buf[..MAX_HEADER_BYTES])
                {
                    return Decoded::Malformed(HEADERS_TOO_LONG);
                }
                return if buf.len() > MAX_MESSAGE_BYTES {
                    Decoded::OversizedLine { end: None }
                } else {
                    Decoded::Incomplete(Cursor::Line { scanned: buf.len() })
                };
            };
            if next > MAX_MESSAGE_BYTES {
                return Decoded::OversizedLine { end: Some(next) };
            }
            let line = &buf[..text_end];
            if header(line).is_none() {
                return if header_like(line) {
                    Decoded::Malformed("a header line that starts with whitespace")
                } else {
                    Decoded::Message {
                        body: 0..text_end,
                        end: next,
                        framing: Framing::Ndjson,
                    }
                };
            }
            // A header block: walk it from this line, whose newline is known.
            (0, next - 1, None)
        }
        Cursor::Headers {
            at,
            scanned,
            length,
        } => (at, scanned, length),
        Cursor::Body { start, len } => return framed_body(buf, start, len),
    };
    loop {
        let Some((text_end, next)) = line_end(buf, at, scanned) else {
            return if buf.len() > MAX_HEADER_BYTES {
                Decoded::Malformed(HEADERS_TOO_LONG)
            } else {
                Decoded::Incomplete(Cursor::Headers {
                    at,
                    scanned: buf.len(),
                    length,
                })
            };
        };
        if next > MAX_HEADER_BYTES {
            return Decoded::Malformed(HEADERS_TOO_LONG);
        }
        let line = &buf[at..text_end];
        if line.is_empty() {
            return match length {
                Some(len) => framed_body(buf, next, len),
                None => Decoded::Malformed("no Content-Length header"),
            };
        }
        let Some((name, value)) = header(line) else {
            return Decoded::Malformed("a line that is not a header before the blank line");
        };
        if name.eq_ignore_ascii_case(b"content-length") {
            if length.is_some() {
                return Decoded::Malformed("more than one Content-Length header");
            }
            length = byte_count(value);
            if length.is_none() {
                return Decoded::Malformed("Content-Length is not a byte count");
            }
        }
        at = next;
        scanned = next;
    }
}

/// The body of `len` bytes from `start`, once all of it has arrived.
fn framed_body(buf: &[u8], start: usize, len: usize) -> Decoded {
    if len > MAX_MESSAGE_BYTES {
        Decoded::OversizedBody { start, len }
    } else if buf.len() < start + len {
        Decoded::Incomplete(Cursor::Body { start, len })
    } else {
        Decoded::Message {
            body: start..start + len,
            end: start + len,
            framing: Framing::ContentLength,
        }
    }
}

/// The line starting at `from`, once its `\n` has arrived: where its text
/// ends (before any `\r`) and where the next line starts. The search starts
/// at `search_from`, when the bytes before it are known to hold no newline.
fn line_end(buf: &[u8], from: usize, search_from: usize) -> Option<(usize, usize)> {
    let newline = search_from + buf[search_from..].iter().position(|byte| *byte == b'\n')?;
    let text_end = if newline > from && buf[newline - 1] == b'\r' {
        newline - 1
    } else {
        newline
    };
    Some((text_end, newline + 1))
}

/// `Name: value`, with a token for the name.
fn header(line: &[u8]) -> Option<(&[u8], &[u8])> {
    let colon = line.iter().position(|byte| *byte == b':')?;
    let (name, value) = (&line[..colon], &line[colon + 1..]);
    let token = !name.is_empty() && name.iter().all(|byte| token_byte(*byte));
    token.then_some((name, value))
}

/// Whether `line` is a header line once leading whitespace is ignored.
fn header_like(line: &[u8]) -> bool {
    header(line.trim_ascii_start()).is_some()
}

fn token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')
}

/// A `Content-Length` value: ASCII digits, with spaces or tabs around them
/// at most.
fn byte_count(value: &[u8]) -> Option<usize> {
    let digits = std::str::from_utf8(value)
        .ok()?
        .trim_matches(|byte| byte == ' ' || byte == '\t');
    let numeric = !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit());
    numeric.then(|| digits.parse().ok()).flatten()
}

/// The empty lines at the start of `buf`: each a `\n` or a `\r\n`. Any other
/// byte starts a line, a `\r` on its own included.
fn blank_lines(buf: &[u8]) -> usize {
    let mut at = 0;
    loop {
        at += match buf[at..] {
            [b'\n', ..] => 1,
            [b'\r', b'\n', ..] => 2,
            _ => return at,
        };
    }
}

/// Where a `Content-Length` header line starts in `bytes`, if one does, or
/// where the start of one is cut short by their end: at their start, or
/// after a byte that no header name holds.
fn header_start(bytes: &[u8]) -> Option<usize> {
    (0..bytes.len()).find(|&at| {
        let starts = at == 0 || !token_byte(bytes[at - 1]);
        let len = CONTENT_LENGTH.len().min(bytes.len() - at);
        starts && bytes[at..at + len].eq_ignore_ascii_case(&CONTENT_LENGTH[..len])
    })
}

/// What an id counts toward [`MAX_OUTSTANDING_ID_BYTES`]: the bytes of a
/// string; a number takes no room beyond its entry.
fn id_bytes(id: &RequestId) -> usize {
    match id {
        RequestId::String(id) => id.len(),
        RequestId::Number(_) => 0,
    }
}

fn parse(body: &[u8]) -> serde_json::Result<ClientJsonRpcMessage> {
    serde_json::from_slice(body.strip_prefix(UTF8_BOM).unwrap_or(body))
}

/// The id of the request `message` answers, if it is a reply.
fn reply_id(message: &ServerJsonRpcMessage) -> Option<&RequestId> {
    match message {
        JsonRpcMessage::Response(response) => Some(&response.id),
        JsonRpcMessage::Error(error) => error.id.as_ref(),
        JsonRpcMessage::Request(_) | JsonRpcMessage::Notification(_) => None,
    }
}

/// Why a reply longer than [`MAX_MESSAGE_BYTES`] is answered with an error,
/// as reported to the client.
pub(crate) const REPLY_TOO_LONG: &str = "the reply is above the size limit for a message";

#[cfg(test)]
thread_local! {
    /// How many messages this thread has encoded to send: a test checks
    /// that a reply is encoded only when it is its turn to be written.
    static ENCODED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// `message` as a frame. One longer than [`MAX_MESSAGE_BYTES`] as its
/// reader counts it (see `encode`) is not sent: for a reply, the frame of
/// an `Internal error` with its id stands in, so its request is still
/// answered; any other message is an error.
fn encode_reply(message: ServerJsonRpcMessage, framing: Framing) -> io::Result<Vec<u8>> {
    #[cfg(test)]
    ENCODED.with(|encoded| encoded.set(encoded.get() + 1));
    match encode(&message, framing) {
        Err(error) if error.is_io() => {
            let Some(id) = reply_id(&message) else {
                tracing::error!(
                    max_bytes = MAX_MESSAGE_BYTES,
                    "not sending a message longer than the limit"
                );
                return Err(error.into());
            };
            tracing::error!(
                max_bytes = MAX_MESSAGE_BYTES,
                "answering a request whose reply is longer than the limit with an error"
            );
            let too_long = ErrorData::internal_error("Internal error", Some(REPLY_TOO_LONG.into()));
            let stand_in = ServerJsonRpcMessage::error(too_long, Some(id.clone()));
            Ok(encode(&stand_in, framing)?)
        }
        frame => Ok(frame?),
    }
}

/// `message` as a frame: an error of the `Io` category for one longer than
/// [`MAX_MESSAGE_BYTES`], which is not encoded past that. The limit is on
/// what the reader of the frame counts: a framed body, or a line with its
/// newline, so the JSON of a line may be one byte shorter. `rmcp`'s reader
/// drops a line that is over the limit only by its newline, as `decode`
/// does here.
fn encode(message: &ServerJsonRpcMessage, framing: Framing) -> serde_json::Result<Vec<u8>> {
    let limit = match framing {
        Framing::Ndjson => MAX_MESSAGE_BYTES - 1,
        Framing::ContentLength => MAX_MESSAGE_BYTES,
    };
    let mut body = Limited {
        bytes: Vec::new(),
        limit,
    };
    serde_json::to_writer(&mut body, message)?;
    let mut body = body.bytes;
    Ok(match framing {
        Framing::Ndjson => {
            body.push(b'\n');
            body
        }
        Framing::ContentLength => {
            let mut frame = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
            frame.extend_from_slice(&body);
            frame
        }
    })
}

/// A buffer that takes `limit` bytes and no more.
struct Limited {
    bytes: Vec<u8>,
    limit: usize,
}

impl io::Write for Limited {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.bytes.len() + bytes.len() > self.limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "a message longer than the limit",
            ));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::pin::Pin;
    use std::task::{Context, Poll};
    use std::time::{Duration, Instant};

    use rmcp::model::{JsonRpcMessage, RequestId, ServerResult};
    use rmcp::ServiceExt;
    use serde_json::{json, Value};
    use tokio::io::{AsyncReadExt, AsyncWriteExt, ReadBuf};

    use super::*;
    use crate::handler_budget::{MAX_RESULT_BYTES, MAX_RUNNING_HANDLERS};

    const PARSE_ERROR: i64 = -32700;
    const INVALID_REQUEST: i64 = -32600;

    fn ping(id: i64) -> String {
        format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"ping"}}"#)
    }

    fn framed(json: &str) -> Vec<u8> {
        format!("Content-Length: {}\r\n\r\n{json}", json.len()).into_bytes()
    }

    /// `json` framed with a `Content-Length` of `declared`, right or not.
    fn framed_as(json: &str, declared: usize) -> Vec<u8> {
        format!("Content-Length: {declared}\r\n\r\n{json}").into_bytes()
    }

    fn line(json: &str) -> Vec<u8> {
        format!("{json}\n").into_bytes()
    }

    /// A ping whose line, newline included, is `size` bytes.
    fn sized_line(id: i64, size: usize) -> Vec<u8> {
        let head =
            format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"ping","params":{{"_meta":{{"pad":""#);
        let tail = "\"}}}\n";
        let pad = "x".repeat(size - head.len() - tail.len());
        format!("{head}{pad}{tail}").into_bytes()
    }

    fn cancel(id: i64) -> String {
        format!(
            r#"{{"jsonrpc":"2.0","method":"notifications/cancelled","params":{{"requestId":{id}}}}}"#
        )
    }

    fn reply(id: i64) -> ServerJsonRpcMessage {
        ServerJsonRpcMessage::response(ServerResult::empty(()), RequestId::Number(id))
    }

    fn request_id(message: &ClientJsonRpcMessage) -> i64 {
        match message {
            JsonRpcMessage::Request(request) => match &request.id {
                RequestId::Number(id) => *id,
                RequestId::String(id) => panic!("string id {id}"),
            },
            other => panic!("not a request: {other:?}"),
        }
    }

    /// Drive the transport over `read` to the end of the stream: every
    /// message with the framing it arrived in, and what the transport wrote
    /// on its own.
    async fn drive<R: AsyncRead + Send + Unpin>(
        read: R,
    ) -> (Vec<(Framing, ClientJsonRpcMessage)>, Vec<u8>) {
        let mut transport = StdioTransport::new(read, Vec::new());
        let mut messages = Vec::new();
        while let Some(message) = transport.receive().await {
            // Nothing answers the requests here: each gives its place back
            // as its reply being written would.
            transport.places.clear();
            messages.push((transport.last_seen, message));
        }
        let written = transport.write.lock().await.stream.take().unwrap();
        (messages, written)
    }

    /// The id of every request of `read`, with the framing it arrived in,
    /// and the error replies written: the framing, code and reason of each.
    async fn ids_and_errors<R: AsyncRead + Send + Unpin>(
        read: R,
    ) -> (Vec<(Framing, i64)>, Vec<(Framing, i64, String)>) {
        let (messages, written) = drive(read).await;
        let ids = messages
            .iter()
            .map(|(framing, message)| (*framing, request_id(message)))
            .collect();
        (ids, errors_in(&written))
    }

    async fn ids_from<R: AsyncRead + Send + Unpin>(read: R) -> Vec<(Framing, i64)> {
        ids_and_errors(read).await.0
    }

    async fn received_ids(input: &[u8]) -> Vec<(Framing, i64)> {
        ids_from(input).await
    }

    /// The messages in `bytes`, each with the framing it is in.
    fn messages_in(mut bytes: &[u8]) -> Vec<(Framing, Value)> {
        let mut messages = Vec::new();
        loop {
            match decode(bytes, Cursor::START) {
                Decoded::Message { body, end, framing } => {
                    messages.push((framing, serde_json::from_slice(&bytes[body]).unwrap()));
                    bytes = &bytes[end..];
                }
                Decoded::Blank(len) => bytes = &bytes[len..],
                Decoded::Incomplete(_) => {
                    assert!(bytes.is_empty(), "{} undecoded bytes", bytes.len());
                    return messages;
                }
                other => panic!("{other:?} in the output"),
            }
        }
    }

    /// The error replies that make up `bytes`: the framing, code and reason
    /// (the `data` of a parse error, else the message) of each.
    fn errors_in(bytes: &[u8]) -> Vec<(Framing, i64, String)> {
        messages_in(bytes)
            .into_iter()
            .map(|(framing, reply)| {
                assert_eq!(reply["id"], Value::Null, "{reply}");
                let error = &reply["error"];
                let reason = error["data"].as_str().or(error["message"].as_str());
                (
                    framing,
                    error["code"].as_i64().unwrap(),
                    reason.unwrap().into(),
                )
            })
            .collect()
    }

    /// The `Message too large` replies that make up `bytes`: the framing
    /// and id of each.
    fn too_large_in(bytes: &[u8]) -> Vec<(Framing, Value)> {
        messages_in(bytes)
            .into_iter()
            .map(|(framing, reply)| {
                assert_eq!(reply["error"]["code"], json!(INVALID_REQUEST), "{reply}");
                assert_eq!(reply["error"]["message"], json!("Message too large"));
                assert_eq!(reply["error"]["data"], json!(too_large()));
                (framing, reply["id"].clone())
            })
            .collect()
    }

    fn codes(errors: &[(Framing, i64, String)]) -> Vec<(Framing, i64)> {
        errors
            .iter()
            .map(|(framing, code, _)| (*framing, *code))
            .collect()
    }

    fn parse_error_for(reason: &str) -> (Framing, i64, String) {
        (Framing::ContentLength, PARSE_ERROR, reason.into())
    }

    /// A stream that hands out one byte per read.
    struct ByteAtATime<'a>(&'a [u8]);

    impl AsyncRead for ByteAtATime<'_> {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            if let Some((first, rest)) = self.0.split_first() {
                buf.put_slice(&[*first]);
                self.0 = rest;
            }
            Poll::Ready(Ok(()))
        }
    }

    /// The replies on `client`, decoded with the framing each arrived in.
    async fn read_replies(
        client: &mut tokio::io::DuplexStream,
        count: usize,
    ) -> Vec<(Framing, Value)> {
        let mut buf = Vec::new();
        let mut replies = Vec::new();
        while replies.len() < count {
            match decode(&buf, Cursor::START) {
                Decoded::Message { body, end, framing } => {
                    replies.push((framing, serde_json::from_slice(&buf[body]).unwrap()));
                    buf.drain(..end);
                }
                Decoded::Blank(len) => {
                    buf.drain(..len);
                }
                Decoded::Incomplete(_) => {
                    let mut chunk = [0; 4096];
                    let read = client.read(&mut chunk).await.unwrap();
                    assert!(read > 0, "stream ended after {replies:?}");
                    buf.extend_from_slice(&chunk[..read]);
                }
                other => panic!("{other:?} in replies"),
            }
        }
        replies
    }

    #[tokio::test]
    async fn ndjson_single_and_multi_message_streams() {
        let single = line(&ping(1));
        assert_eq!(received_ids(&single).await, [(Framing::Ndjson, 1)]);

        let many = [line(&ping(1)), line(&ping(2)), line(&ping(3))].concat();
        let ids = [
            (Framing::Ndjson, 1),
            (Framing::Ndjson, 2),
            (Framing::Ndjson, 3),
        ];
        assert_eq!(received_ids(&many).await, ids);
    }

    #[tokio::test]
    async fn ndjson_accepts_crlf_blank_lines_and_a_byte_order_mark() {
        let input = [
            b"\r\n\n".as_slice(),
            &format!("{}\r\n", ping(1)).into_bytes(),
            b"\n\n",
            UTF8_BOM,
            &line(&ping(2)),
        ]
        .concat();
        assert_eq!(
            received_ids(&input).await,
            [(Framing::Ndjson, 1), (Framing::Ndjson, 2)]
        );
    }

    #[tokio::test]
    async fn ndjson_drops_a_trailing_line_without_newline() {
        let input = [line(&ping(1)), ping(2).into_bytes()].concat();
        let (ids, errors) = ids_and_errors(input.as_slice()).await;
        assert_eq!(ids, [(Framing::Ndjson, 1)]);
        assert!(errors.is_empty(), "{errors:?}");
    }

    #[tokio::test]
    async fn content_length_single_and_multi_message_streams() {
        let single = framed(&ping(1));
        assert_eq!(received_ids(&single).await, [(Framing::ContentLength, 1)]);

        let many = [framed(&ping(1)), framed(&ping(2)), framed(&ping(3))].concat();
        let ids = [
            (Framing::ContentLength, 1),
            (Framing::ContentLength, 2),
            (Framing::ContentLength, 3),
        ];
        assert_eq!(received_ids(&many).await, ids);
    }

    #[tokio::test]
    async fn content_length_accepts_bare_lf_extra_headers_and_any_case() {
        let json = ping(1);
        let input = format!(
            "content-type: application/vscode-jsonrpc; charset=utf-8\n\
             CONTENT-LENGTH:  {}  \n\
             X-Trace: a:b:c\n\
             \n\
             {json}",
            json.len()
        );
        assert_eq!(
            received_ids(input.as_bytes()).await,
            [(Framing::ContentLength, 1)]
        );
    }

    #[test]
    fn content_length_values_are_digits_with_spaces_or_tabs_around_them_at_most() {
        let block = |value: &str| format!("Content-Length:{value}\r\n\r\n12345").into_bytes();
        for value in ["5", " 5", "5 ", "\t5\t", "  5  ", "05"] {
            let start = block(value).len() - 5;
            assert_eq!(
                decode(&block(value), Cursor::START),
                Decoded::Message {
                    body: start..start + 5,
                    end: start + 5,
                    framing: Framing::ContentLength,
                },
                "{value:?}"
            );
        }
        for value in [
            "+5", "-5", "5 5", "", " ", "0x5", "5_000", "5.0", "٥", "\u{a0}5",
        ] {
            assert_eq!(
                decode(&block(value), Cursor::START),
                Decoded::Malformed("Content-Length is not a byte count"),
                "{value:?}"
            );
        }
        let twice = b"Content-Length: 5\r\nContent-Length: 5\r\n\r\n12345";
        assert_eq!(
            decode(twice, Cursor::START),
            Decoded::Malformed("more than one Content-Length header")
        );
    }

    #[tokio::test]
    async fn content_length_counts_bytes_of_a_multibyte_body() {
        let json = r#"{"jsonrpc":"2.0","id":"héllo → 🙂","method":"ping"}"#;
        assert!(json.chars().count() < json.len());
        let input = [framed(json), framed(&ping(2))].concat();
        let (messages, _) = drive(input.as_slice()).await;
        let JsonRpcMessage::Request(first) = &messages[0].1 else {
            panic!("{messages:?}");
        };
        assert_eq!(first.id, RequestId::String("héllo → 🙂".into()));
        assert_eq!(request_id(&messages[1].1), 2);
    }

    #[tokio::test]
    async fn content_length_body_may_span_lines_and_be_followed_by_a_newline() {
        let json = "{\n  \"jsonrpc\": \"2.0\",\n  \"id\": 1,\n  \"method\": \"ping\"\n}";
        let input = [framed(json), b"\r\n".to_vec(), line(&ping(2))].concat();
        assert_eq!(
            received_ids(&input).await,
            [(Framing::ContentLength, 1), (Framing::Ndjson, 2)]
        );
    }

    #[tokio::test]
    async fn mixed_streams_detect_the_framing_per_message() {
        let input = [
            line(&ping(1)),
            framed(&ping(2)),
            framed(&ping(3)),
            b"\n".to_vec(),
            line(&ping(4)),
            framed(&ping(5)),
        ]
        .concat();
        assert_eq!(
            received_ids(&input).await,
            [
                (Framing::Ndjson, 1),
                (Framing::ContentLength, 2),
                (Framing::ContentLength, 3),
                (Framing::Ndjson, 4),
                (Framing::ContentLength, 5),
            ]
        );
    }

    #[tokio::test]
    async fn split_reads_one_byte_at_a_time() {
        let multibyte =
            r#"{"jsonrpc":"2.0","id":3,"method":"ping","params":{"_meta":{"note":"→🙂"}}}"#;
        let input = [
            framed(&ping(1)),
            line(&ping(2)),
            framed(multibyte),
            b"\r\n\r\n".to_vec(),
            framed(&ping(4)),
        ]
        .concat();
        let ids = ids_from(ByteAtATime(&input)).await;
        assert_eq!(
            ids,
            [
                (Framing::ContentLength, 1),
                (Framing::Ndjson, 2),
                (Framing::ContentLength, 3),
                (Framing::ContentLength, 4),
            ]
        );
    }

    #[tokio::test]
    async fn a_header_block_that_cannot_be_used_is_answered_with_a_parse_error_and_closes_the_stream(
    ) {
        let blocks: [(&[u8], &str); 7] = [
            (
                b"Content-Length: abc\r\n\r\n",
                "Content-Length is not a byte count",
            ),
            (
                b"Content-Length: +5\r\n\r\n12345",
                "Content-Length is not a byte count",
            ),
            (
                b" Content-Length: 5\r\n\r\n12345",
                "a header line that starts with whitespace",
            ),
            (
                b"Content-Length: 5\r\nnot a header line\r\n\r\n12345",
                "a line that is not a header before the blank line",
            ),
            (
                b"Content-Length: 5\r\nContent-Length: 5\r\n\r\n12345",
                "more than one Content-Length header",
            ),
            (
                b"Content-Type: text/plain\r\n\r\n",
                "no Content-Length header",
            ),
            // The blank line is missing, so the next frame's header line
            // continues the block.
            (
                b"Content-Length: 10\r\n",
                "more than one Content-Length header",
            ),
        ];
        for (block, reason) in blocks {
            // The frames after the block are framed too: nothing but the
            // block's own end could separate them from its body.
            let input = [
                framed(&ping(1)),
                block.to_vec(),
                framed(&ping(2)),
                framed(&ping(3)),
            ]
            .concat();
            let block = String::from_utf8_lossy(block);
            let (ids, errors) = ids_and_errors(input.as_slice()).await;
            assert_eq!(ids, [(Framing::ContentLength, 1)], "{block}");
            assert_eq!(errors, [parse_error_for(reason)], "{block}");
            let (ids, errors) = ids_and_errors(ByteAtATime(&input)).await;
            assert_eq!(ids, [(Framing::ContentLength, 1)], "{block}");
            assert_eq!(errors, [parse_error_for(reason)], "{block}");
        }
    }

    #[tokio::test]
    async fn a_body_shorter_than_its_declared_length_loses_its_frame_but_not_the_frames_after_it() {
        // The declared length runs past the body, over the next frame and
        // into the one after it.
        let overrun = framed(&ping(3)).len() - 8;
        let input = [
            framed(&ping(1)),
            framed_as(&ping(2), ping(2).len() + overrun),
            framed(&ping(3)),
            framed(&ping(4)),
        ]
        .concat();
        let ids = [
            (Framing::ContentLength, 1),
            (Framing::ContentLength, 3),
            (Framing::ContentLength, 4),
        ];
        let (got, errors) = ids_and_errors(input.as_slice()).await;
        assert_eq!(got, ids);
        assert_eq!(codes(&errors), [(Framing::ContentLength, PARSE_ERROR)]);
        let (got, errors) = ids_and_errors(ByteAtATime(&input)).await;
        assert_eq!(got, ids);
        assert_eq!(codes(&errors), [(Framing::ContentLength, PARSE_ERROR)]);
    }

    #[tokio::test]
    async fn a_body_longer_than_its_declared_length_loses_its_frame_but_not_the_frames_after_it() {
        // The declared length stops short of the body, whose tail then sits
        // in front of the next frame's header line.
        let input = [
            framed(&ping(1)),
            framed_as(&ping(2), ping(2).len() - 1),
            framed(&ping(3)),
            framed(&ping(4)),
        ]
        .concat();
        let ids = [
            (Framing::ContentLength, 1),
            (Framing::ContentLength, 3),
            (Framing::ContentLength, 4),
        ];
        // One error for the body, one for its tail.
        let expected = [
            (Framing::ContentLength, PARSE_ERROR),
            (Framing::ContentLength, PARSE_ERROR),
        ];
        let (got, errors) = ids_and_errors(input.as_slice()).await;
        assert_eq!(got, ids);
        assert_eq!(codes(&errors), expected);
        let (got, errors) = ids_and_errors(ByteAtATime(&input)).await;
        assert_eq!(got, ids);
        assert_eq!(codes(&errors), expected);
    }

    #[tokio::test]
    async fn a_declared_length_that_cuts_into_the_next_header_loses_its_frame_but_not_the_frames_after_it(
    ) {
        // The declared length runs past the body into the next frame's
        // header line, by fewer bytes than the header's name has: whether
        // the rest of the name arrives with them or later, the frame is found.
        for overrun in 1..CONTENT_LENGTH.len() {
            let input = [
                framed(&ping(1)),
                framed_as(&ping(2), ping(2).len() + overrun),
                framed(&ping(3)),
                framed(&ping(4)),
            ]
            .concat();
            let ids = [
                (Framing::ContentLength, 1),
                (Framing::ContentLength, 3),
                (Framing::ContentLength, 4),
            ];
            // The whole stream in one read (it is shorter than the reader's
            // buffer), then one byte at a time.
            let (got, errors) = ids_and_errors(input.as_slice()).await;
            assert_eq!(got, ids, "overrun {overrun}");
            assert_eq!(
                codes(&errors),
                [(Framing::ContentLength, PARSE_ERROR)],
                "overrun {overrun}"
            );
            let (got, errors) = ids_and_errors(ByteAtATime(&input)).await;
            assert_eq!(got, ids, "overrun {overrun}");
            assert_eq!(
                codes(&errors),
                [(Framing::ContentLength, PARSE_ERROR)],
                "overrun {overrun}"
            );
        }
    }

    #[tokio::test]
    async fn bytes_kept_as_a_possible_header_are_dropped_unless_a_usable_header_block_follows() {
        // A body cut short right after `"c`: its last byte could start the
        // name of the next frame's header, but the rest of the body follows
        // it, not a header line. One error for the body, one for its tail.
        let json = r#"{"jsonrpc":"2.0","id":2,"method":"ping","params":{"c":1}}"#;
        let cut = json.find(r#""c""#).unwrap() + 2;
        let input = [framed(&ping(1)), framed_as(json, cut), framed(&ping(3))].concat();
        let ids = [(Framing::ContentLength, 1), (Framing::ContentLength, 3)];
        let expected = [
            (Framing::ContentLength, PARSE_ERROR),
            (Framing::ContentLength, PARSE_ERROR),
        ];
        let (got, errors) = ids_and_errors(input.as_slice()).await;
        assert_eq!(got, ids);
        assert_eq!(codes(&errors), expected);
        let (got, errors) = ids_and_errors(ByteAtATime(&input)).await;
        assert_eq!(got, ids);
        assert_eq!(codes(&errors), expected);

        // A declared length that overruns by one byte into a header block
        // without a `Content-Length`: the byte kept is dropped, and the block
        // closes the stream as it would have without the overrun.
        let input = [
            framed(&ping(1)),
            framed_as(&ping(2), ping(2).len() + 1),
            b"Cache: 1\r\n\r\n".to_vec(),
            framed(&ping(3)),
        ]
        .concat();
        let (got, errors) = ids_and_errors(input.as_slice()).await;
        assert_eq!(got, [(Framing::ContentLength, 1)]);
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert_eq!(errors[1], parse_error_for("no Content-Length header"));
    }

    #[tokio::test]
    async fn input_that_is_not_json_is_answered_with_a_parse_error_and_the_stream_goes_on() {
        // A line, then a framed body, neither JSON; the body is last, so its
        // error is still pending when the stream ends.
        let input = [
            line("not json"),
            line(&ping(1)),
            framed(&ping(2)),
            framed("not json either"),
        ]
        .concat();
        let (ids, errors) = ids_and_errors(input.as_slice()).await;
        assert_eq!(ids, [(Framing::Ndjson, 1), (Framing::ContentLength, 2)]);
        assert_eq!(
            codes(&errors),
            [
                (Framing::Ndjson, PARSE_ERROR),
                (Framing::ContentLength, PARSE_ERROR),
            ]
        );
    }

    #[tokio::test]
    async fn a_header_flood_is_rejected_at_the_header_cap_without_reading_on() {
        let padded = |head: &str, size: usize| [head.as_bytes(), &b"a".repeat(size)].concat();
        let lines = |size: usize| b"X: y\r\n".repeat(size / 6);
        let floods = [
            padded("X-Pad: ", 2 << 20),
            padded("Content-Length: 5\r\nX-Pad: ", 2 << 20),
            lines(2 << 20),
            lines(20 << 20),
            padded("X-Pad: ", 20 << 20),
        ];
        for flood in floods {
            let input = [framed(&ping(1)), flood, framed(&ping(2))].concat();
            let started = Instant::now();
            let mut transport = StdioTransport::new(input.as_slice(), Vec::new());
            assert_eq!(request_id(&transport.receive().await.unwrap()), 1);
            assert!(transport.receive().await.is_none());
            let elapsed = started.elapsed();
            // Rejected on the read that takes the block past the cap: the
            // rest of the flood is neither read nor scanned.
            let read = input.len() - transport.read.get_ref().len();
            assert!(read < 4 * MAX_HEADER_BYTES, "{read} bytes read");
            assert!(transport.buf.len() <= 2 * MAX_HEADER_BYTES);
            assert!(elapsed < Duration::from_millis(500), "{elapsed:?}");
            let written = transport.write.lock().await.stream.take().unwrap();
            assert_eq!(errors_in(&written), [parse_error_for(HEADERS_TOO_LONG)]);
        }
    }

    #[tokio::test]
    async fn a_header_block_of_many_short_lines_above_the_cap_closes_the_stream() {
        let lines = b"X: y\r\n".repeat(MAX_HEADER_BYTES / 6 + 1);
        let input = [framed(&ping(1)), lines, framed(&ping(2))].concat();
        let (ids, errors) = ids_and_errors(input.as_slice()).await;
        assert_eq!(ids, [(Framing::ContentLength, 1)]);
        assert_eq!(errors, [parse_error_for(HEADERS_TOO_LONG)]);
        let (ids, errors) = ids_and_errors(ByteAtATime(&input)).await;
        assert_eq!(ids, [(Framing::ContentLength, 1)]);
        assert_eq!(errors, [parse_error_for(HEADERS_TOO_LONG)]);
    }

    #[tokio::test]
    async fn a_header_block_at_the_cap_is_accepted_and_one_byte_over_is_not() {
        // A header block of exactly `size` bytes, blank line included.
        let block = |json: &str, size: usize| {
            let head = format!("Content-Length: {}\r\nX-Pad: ", json.len());
            let pad = "x".repeat(size - head.len() - b"\r\n\r\n".len());
            format!("{head}{pad}\r\n\r\n{json}").into_bytes()
        };
        let at_cap = [block(&ping(1), MAX_HEADER_BYTES), line(&ping(2))].concat();
        let ids = [(Framing::ContentLength, 1), (Framing::Ndjson, 2)];
        assert_eq!(received_ids(&at_cap).await, ids);
        assert_eq!(ids_from(ByteAtATime(&at_cap)).await, ids);

        let over = [framed(&ping(1)), block(&ping(2), MAX_HEADER_BYTES + 1)].concat();
        let (ids, errors) = ids_and_errors(over.as_slice()).await;
        assert_eq!(ids, [(Framing::ContentLength, 1)]);
        assert_eq!(errors, [parse_error_for(HEADERS_TOO_LONG)]);
    }

    #[tokio::test]
    async fn a_frame_cut_off_by_the_end_of_the_stream_is_dropped() {
        let tails: [&[u8]; 2] = [
            b"Content-Length: 10\r\n",
            b"Content-Length: 100\r\n\r\n{\"jsonrpc\"",
        ];
        for tail in tails {
            let input = [framed(&ping(1)), tail.to_vec()].concat();
            let (ids, errors) = ids_and_errors(input.as_slice()).await;
            assert_eq!(ids, [(Framing::ContentLength, 1)]);
            assert!(errors.is_empty(), "{errors:?}");
        }
    }

    /// The id of every request of `read`, with the framing it arrived in,
    /// and the framing and id of each `Message too large` reply written.
    async fn ids_and_too_large<R: AsyncRead + Send + Unpin>(
        read: R,
    ) -> (Vec<(Framing, i64)>, Vec<(Framing, Value)>) {
        let (messages, written) = drive(read).await;
        let ids = messages
            .iter()
            .map(|(framing, message)| (*framing, request_id(message)))
            .collect();
        (ids, too_large_in(&written))
    }

    #[tokio::test]
    async fn a_line_at_the_limit_is_delivered_and_one_byte_over_is_answered_as_too_large() {
        let at_limit = sized_line(1, MAX_MESSAGE_BYTES);
        let over = sized_line(2, MAX_MESSAGE_BYTES + 1);
        let input = [at_limit.clone(), over, line(&ping(3))].concat();
        // A read never spans a `chain` boundary, and a part shorter than the
        // reader's buffer arrives in one read: the read that takes the second
        // line past the limit holds its newline too.
        let split = at_limit.len() + MAX_MESSAGE_BYTES - 100;
        let read = (&input[..split]).chain(&input[split..]);
        let (ids, too_large) = ids_and_too_large(read).await;
        assert_eq!(ids, [(Framing::Ndjson, 1), (Framing::Ndjson, 3)]);
        assert_eq!(too_large, [(Framing::Ndjson, json!(2))]);
    }

    #[tokio::test]
    async fn an_oversized_line_whose_newline_arrives_later_is_skipped_through_its_end() {
        let over = sized_line(1, MAX_MESSAGE_BYTES + 2);
        let input = [over, line(&ping(2))].concat();
        // The read that takes the line past the limit stops short of its
        // newline, which the read after it brings.
        let crossing = MAX_MESSAGE_BYTES + 1;
        let read = (&input[..crossing - 100])
            .chain(&input[crossing - 100..crossing])
            .chain(&input[crossing..]);
        let (ids, too_large) = ids_and_too_large(read).await;
        assert_eq!(ids, [(Framing::Ndjson, 2)]);
        assert_eq!(too_large, [(Framing::Ndjson, json!(1))]);
    }

    /// A ping request with `id` and a `params` string `size` bytes long, its
    /// id before or after its params, framed or a line.
    fn large_request(id: &Value, size: usize, id_first: bool, framed: bool) -> Vec<u8> {
        let pad = "x".repeat(size);
        let json = if id_first {
            format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"ping","params":{{"pad":"{pad}"}}}}"#)
        } else {
            format!(r#"{{"jsonrpc":"2.0","method":"ping","params":{{"pad":"{pad}"}},"id":{id}}}"#)
        };
        frame_of(&json, framed)
    }

    fn frame_of(json: &str, framed: bool) -> Vec<u8> {
        if framed {
            self::framed(json)
        } else {
            line(json)
        }
    }

    fn framing_of(framed: bool) -> Framing {
        if framed {
            Framing::ContentLength
        } else {
            Framing::Ndjson
        }
    }

    #[tokio::test]
    async fn requests_past_the_limit_are_answered_with_their_id_and_the_stream_goes_on() {
        const MIB: usize = 1 << 20;
        let ids = [json!(7), json!("req-\"7\"")];
        for framed in [false, true] {
            let framing = framing_of(framed);
            // Under the limit: delivered, as before.
            for size in [MIB, 10 * MIB] {
                let input = [
                    large_request(&json!(1), size, true, framed),
                    frame_of(&ping(2), framed),
                ]
                .concat();
                let (delivered, too_large) = ids_and_too_large(input.as_slice()).await;
                assert_eq!(delivered, [(framing, 1), (framing, 2)], "{size}");
                assert!(too_large.is_empty(), "{size}: {too_large:?}");
            }
            // Past it: answered with the id, wherever the id sits in the
            // object, in the request's framing, and the request after it is
            // delivered.
            for size in [16 * MIB + 100, 17_000_000, 50 * MIB] {
                for id in &ids {
                    for id_first in [true, false] {
                        let input = [
                            large_request(id, size, id_first, framed),
                            frame_of(&ping(2), framed),
                        ]
                        .concat();
                        let (delivered, too_large) = ids_and_too_large(input.as_slice()).await;
                        let case = format!("{size} bytes, id {id}, first {id_first}, {framing:?}");
                        assert_eq!(delivered, [(framing, 2)], "{case}");
                        assert_eq!(too_large, [(framing, id.clone())], "{case}");
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn a_message_past_the_limit_with_no_request_id_to_read_is_answered_without_one() {
        let pad = "x".repeat(MAX_MESSAGE_BYTES);
        let messages = [
            // A notification: no id.
            format!(r#"{{"jsonrpc":"2.0","method":"notifications/x","params":{{"pad":"{pad}"}}}}"#),
            // A response: an id, but no method.
            format!(r#"{{"jsonrpc":"2.0","id":3,"result":{{"pad":"{pad}"}}}}"#),
            // An id that is neither a number nor a string.
            format!(r#"{{"jsonrpc":"2.0","id":null,"method":"ping","params":{{"pad":"{pad}"}}}}"#),
            // Not an object.
            format!(r#"["{pad}"]"#),
        ];
        for framed in [false, true] {
            let framing = framing_of(framed);
            for message in &messages {
                let input = [frame_of(message, framed), frame_of(&ping(2), framed)].concat();
                let (delivered, too_large) = ids_and_too_large(input.as_slice()).await;
                assert_eq!(delivered, [(framing, 2)], "{}", &message[..40]);
                assert_eq!(too_large, [(framing, Value::Null)], "{}", &message[..40]);
            }
        }
    }

    #[test]
    fn the_id_scan_reads_the_top_level_id_of_a_request_only() {
        let scan = |json: &str| {
            let mut scan = IdScan::default();
            scan.feed(json.as_bytes());
            scan.request_id()
        };
        let number = Some(RequestId::Number(7));
        let string = |id: &str| Some(RequestId::String(id.into()));
        for (json, expected) in [
            (
                r#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#,
                number.clone(),
            ),
            (r#" {"method":"ping","id":7}"#, number.clone()),
            (
                "\u{feff}{ \"id\" : 7 , \"method\" : \"ping\" }",
                number.clone(),
            ),
            (r#"{"id":7}"#, None),
            (r#"{"id":"a\"b\\c","method":"m"}"#, string("a\"b\\c")),
            // Keys and ids inside nested values are walked past.
            (
                r#"{"params":{"id":1,"s":"\"id\":2"},"method":"m","id":7}"#,
                number.clone(),
            ),
            (
                r#"{"params":[{"id":1},"}"],"id":7,"method":"m"}"#,
                number.clone(),
            ),
            (r#"{"params":{"id":1},"method":"m"}"#, None),
            (r#"{"identifier":7,"methods":"m"}"#, None),
            // Keys are compared decoded, escapes and all.
            (r#"{"\u0069d":7,"\u006dethod":"m"}"#, number.clone()),
            (
                r#"{"\u0069\u0064":7,"\u006D\u0065\u0074\u0068\u006f\u0064":"m"}"#,
                number.clone(),
            ),
            (r#"{"\q":1,"id":7,"method":"m"}"#, number.clone()),
            (r#"{"i\u0064x":7,"method":"m"}"#, None),
            (r#"{"id\u0000":7,"method":"m"}"#, None),
            (r#"{"id":7,"\u006dethods":"m"}"#, None),
            (r#"{"id":7.5,"method":"m"}"#, None),
            (r#"{"id":{"a":1},"method":"m"}"#, None),
            (r#"{"id":true,"method":"m"}"#, None),
            (r#"["id",7]"#, None),
            // An id read before the scan stops still counts.
            (r#"{"method":"m","id":7,"pad":"x"#, number.clone()),
            (r#"{"method":"m","id":7 garbage"#, number),
        ] {
            assert_eq!(scan(json), expected, "{json}");
            // The same, a byte at a time.
            let mut bytes = IdScan::default();
            for byte in json.as_bytes() {
                bytes.feed(&[*byte]);
            }
            assert_eq!(bytes.request_id(), expected, "{json} a byte at a time");
        }
        // An id longer than the outstanding id budget is not read.
        let long = "i".repeat(MAX_OUTSTANDING_ID_BYTES);
        assert_eq!(scan(&format!(r#"{{"id":"{long}","method":"m"}}"#)), None);
        let fits = "i".repeat(MAX_OUTSTANDING_ID_BYTES - 2);
        let json = format!(r#"{{"id":"{fits}","method":"m"}}"#);
        assert_eq!(scan(&json), string(&fits));
    }

    #[tokio::test]
    async fn leading_carriage_returns_count_toward_the_line_limit() {
        // A run of `\r` is not blank lines but part of the line after it,
        // which is dropped past the limit and delivered under it. Blank
        // lines, `\n` or `\r\n`, are skipped as ever.
        let over = [b"\r".repeat(MAX_MESSAGE_BYTES), line(&ping(1))].concat();
        let input = [
            over,
            b"\r\r".to_vec(),
            line(&ping(2)),
            b"\r\n\n".to_vec(),
            line(&ping(3)),
        ]
        .concat();
        let (ids, too_large) = ids_and_too_large(input.as_slice()).await;
        assert_eq!(ids, [(Framing::Ndjson, 2), (Framing::Ndjson, 3)]);
        assert_eq!(too_large, [(Framing::Ndjson, json!(1))]);
    }

    #[tokio::test]
    async fn a_framed_body_above_the_limit_is_skipped_and_the_next_frames_delivered() {
        let input = [
            framed(&"x".repeat(MAX_MESSAGE_BYTES + 1)),
            framed(&ping(2)),
            framed(&ping(3)),
        ]
        .concat();
        let ids = [(Framing::ContentLength, 2), (Framing::ContentLength, 3)];
        // The whole stream in one read.
        let mut transport = StdioTransport::new(&[][..], Vec::new());
        transport.buf = input.clone();
        assert_eq!(request_id(&transport.receive().await.unwrap()), 2);
        assert_eq!(request_id(&transport.receive().await.unwrap()), 3);
        assert!(transport.receive().await.is_none());
        // In chunks, answered without an id: the body is not a request.
        let too_large = vec![(Framing::ContentLength, Value::Null)];
        let answered = (ids.to_vec(), too_large);
        assert_eq!(ids_and_too_large(input.as_slice()).await, answered);
        // The end of the body and the frames after it one byte at a time.
        let tail = input.len() - 2 * framed(&ping(2)).len() - 16;
        let read = (&input[..tail]).chain(ByteAtATime(&input[tail..]));
        assert_eq!(ids_and_too_large(read).await, answered);
    }

    #[tokio::test]
    async fn replies_mirror_the_framing_of_the_request_they_answer() {
        let input = [framed(&ping(1)), line(&ping(2)), framed(&ping(3))].concat();
        let (mut client, server) = tokio::io::duplex(64 * 1024);
        let (_, write) = tokio::io::split(server);
        let mut transport = StdioTransport::new(input.as_slice(), write);
        let before = ServerJsonRpcMessage::notification(
            rmcp::model::ServerNotification::ToolListChangedNotification(Default::default()),
        );
        transport.send(before.clone()).await.unwrap();
        for _ in 0..3 {
            transport.receive().await.unwrap();
        }
        assert!(transport.receive().await.is_none());

        // Answered out of order, each with its request's framing.
        transport.send(reply(2)).await.unwrap();
        transport.send(reply(1)).await.unwrap();
        let error = ServerJsonRpcMessage::error(
            ErrorData::invalid_params("bad", None),
            Some(RequestId::Number(3)),
        );
        transport.send(error).await.unwrap();
        // Not an answer: the framing last seen from the client.
        transport.send(before).await.unwrap();
        transport.close().await.unwrap();

        let mut out = Vec::new();
        client.read_to_end(&mut out).await.unwrap();
        let framed_reply = |json: &str| String::from_utf8(framed(json)).unwrap();
        let expected = [
            "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/tools/list_changed\"}\n".to_string(),
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{}}\n".to_string(),
            framed_reply("{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}"),
            framed_reply(
                "{\"jsonrpc\":\"2.0\",\"id\":3,\"error\":{\"code\":-32602,\"message\":\"bad\"}}",
            ),
            framed_reply("{\"jsonrpc\":\"2.0\",\"method\":\"notifications/tools/list_changed\"}"),
        ]
        .concat();
        assert_eq!(String::from_utf8(out).unwrap(), expected);
        assert!(transport.requests.is_empty());
    }

    #[tokio::test]
    async fn json_that_is_not_a_message_is_answered_before_the_end_of_the_stream_is_reported() {
        let input = [line(&ping(1)), framed(r#"{"hello":"world"}"#)].concat();
        let (mut client, server) = tokio::io::duplex(64 * 1024);
        let (_, write) = tokio::io::split(server);
        let mut transport = StdioTransport::new(input.as_slice(), write);
        assert_eq!(request_id(&transport.receive().await.unwrap()), 1);
        // The reply is still pending when the stream ends: it is written
        // before `receive` reports the end, so closing cannot lose it.
        assert!(transport.receive().await.is_none());
        transport.close().await.unwrap();

        let mut out = Vec::new();
        client.read_to_end(&mut out).await.unwrap();
        let expected =
            framed(r#"{"jsonrpc":"2.0","error":{"code":-32600,"message":"Invalid request"}}"#);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            String::from_utf8(expected).unwrap()
        );
    }

    #[tokio::test]
    async fn stalled_replies_hold_back_decoding_until_each_is_written() {
        let input = [
            line("not json"),
            line(r#"{"hello":"world"}"#),
            line(&ping(1)),
            line(&ping(2)),
        ]
        .concat();
        // Room for part of a reply only, and nobody reading it yet.
        let (mut client, server) = tokio::io::duplex(8);
        let (_, write) = tokio::io::split(server);
        let mut transport = StdioTransport::new(ByteAtATime(&input), write);
        let stalled = tokio::time::timeout(Duration::from_millis(50), transport.receive()).await;
        assert!(stalled.is_err(), "{stalled:?}");
        // Nothing past the message being answered has been decoded: the
        // rest is read ahead, to see the input end, and waits as it came.
        assert_eq!(transport.buf, input[line("not json").len()..]);
        assert!(transport.eof);
        assert!(transport.pending.is_some());

        // Reading the replies lets the transport go on, one reply at a time;
        // the first arrives whole although its write was cancelled part way.
        let (replies, message) = tokio::join!(read_replies(&mut client, 2), transport.receive());
        assert_eq!(request_id(&message.unwrap()), 1);
        assert_eq!(replies[0].0, Framing::Ndjson);
        assert_eq!(replies[0].1["error"]["code"], json!(PARSE_ERROR));
        assert_eq!(replies[1].0, Framing::Ndjson);
        assert_eq!(replies[1].1["error"]["code"], json!(INVALID_REQUEST));
        assert!(transport.pending.is_none());
        assert_eq!(request_id(&transport.receive().await.unwrap()), 2);
    }

    #[tokio::test]
    async fn a_response_sent_while_an_error_reply_is_part_written_follows_it_whole() {
        for framing in [Framing::Ndjson, Framing::ContentLength] {
            let encode = |json: &str| match framing {
                Framing::Ndjson => line(json),
                Framing::ContentLength => framed(json),
            };
            let input = [encode(&ping(1)), encode("not json")].concat();
            // Room for part of the error reply only, and nobody reading it yet.
            let (mut client, server) = tokio::io::duplex(8);
            let (_, write) = tokio::io::split(server);
            let mut transport = StdioTransport::new(ByteAtATime(&input), write);
            assert_eq!(request_id(&transport.receive().await.unwrap()), 1);
            // The error reply's write stalls part way, and `receive` is
            // dropped there: the rest of the frame is left with the writer.
            let stalled =
                tokio::time::timeout(Duration::from_millis(50), transport.receive()).await;
            assert!(stalled.is_err(), "{stalled:?}");
            assert!(matches!(transport.pending, Some(Pending::Writing)));
            assert!(transport.write.lock().await.in_flight.is_some());

            // The response to request 1 finishes the error frame before
            // writing its own, once the client reads.
            let sent = transport.send(reply(1));
            let server = async {
                sent.await.unwrap();
                assert!(transport.receive().await.is_none());
                assert!(transport.pending.is_none());
                transport.close().await.unwrap();
            };
            let drain = async {
                let mut out = Vec::new();
                client.read_to_end(&mut out).await.unwrap();
                out
            };
            let (out, ()) = tokio::join!(drain, server);
            let frames = messages_in(&out);
            assert_eq!(frames.len(), 2, "{frames:?}");
            assert_eq!(frames[0].0, framing, "{frames:?}");
            assert_eq!(frames[0].1["id"], Value::Null, "{frames:?}");
            assert_eq!(frames[0].1["error"]["code"], json!(PARSE_ERROR));
            assert_eq!(frames[1].0, framing, "{frames:?}");
            assert_eq!(frames[1].1["id"], json!(1), "{frames:?}");
            assert_eq!(frames[1].1["result"], json!({}), "{frames:?}");
        }
    }

    #[tokio::test]
    async fn a_cancelled_request_is_forgotten_and_later_replies_keep_their_framing() {
        let input = [
            framed(&ping(1)),
            line(&ping(2)),
            framed(&ping(3)),
            line(&ping(4)),
            line(&cancel(1)),
            framed(&cancel(2)),
        ]
        .concat();
        let (mut client, server) = tokio::io::duplex(64 * 1024);
        let (_, write) = tokio::io::split(server);
        let mut transport = StdioTransport::new(input.as_slice(), write);
        for _ in 0..4 {
            transport.receive().await.unwrap();
        }
        assert_eq!(transport.requests.len(), 4);
        for _ in 0..2 {
            transport.receive().await.unwrap();
        }
        assert_eq!(
            transport.requests,
            [
                (RequestId::Number(3), Framing::ContentLength),
                (RequestId::Number(4), Framing::Ndjson),
            ]
        );
        assert!(transport.receive().await.is_none());

        // Each in its own framing, not the framing last seen.
        transport.send(reply(4)).await.unwrap();
        transport.send(reply(3)).await.unwrap();
        transport.close().await.unwrap();
        let replies = read_replies(&mut client, 2).await;
        assert_eq!(replies[0].0, Framing::Ndjson);
        assert_eq!(replies[0].1["id"], json!(4));
        assert_eq!(replies[1].0, Framing::ContentLength);
        assert_eq!(replies[1].1["id"], json!(3));
        assert!(transport.requests.is_empty());
    }

    /// `count` pings, newline-delimited, with ids from 1.
    fn pings(count: usize) -> Vec<u8> {
        (1..=count as i64).flat_map(|id| line(&ping(id))).collect()
    }

    #[tokio::test]
    async fn a_request_past_the_places_in_flight_waits_until_a_reply_is_written() {
        // A framed request and newline-delimited ones take every place; one
        // more has to wait.
        let last = MAX_REQUESTS_IN_FLIGHT as i64;
        let mut input = framed(&ping(1));
        for id in 2..=last + 1 {
            input.extend(line(&ping(id)));
        }
        let (mut stdin, read) = tokio::io::duplex(input.len());
        // Room for part of a reply only, and nobody reading it yet.
        let (mut client, server) = tokio::io::duplex(8);
        let (_, write) = tokio::io::split(server);
        let mut transport = StdioTransport::new(read, write);
        stdin.write_all(&input).await.unwrap();
        for id in 1..=last {
            assert_eq!(request_id(&transport.receive().await.unwrap()), id);
        }
        // The request past the places is neither passed on nor answered.
        let waiting = tokio::time::timeout(Duration::from_millis(50), transport.receive()).await;
        assert!(waiting.is_err(), "{waiting:?}");
        assert_eq!(transport.requests.len(), MAX_REQUESTS_IN_FLIGHT);
        assert_eq!(transport.held.len(), 1);
        assert!(transport.pending.is_none());

        // A reply handed over frees no place while its write is stalled.
        let sent = tokio::spawn(transport.send(reply(1)));
        let waiting = tokio::time::timeout(Duration::from_millis(50), transport.receive()).await;
        assert!(waiting.is_err(), "{waiting:?}");
        assert!(!sent.is_finished());
        assert_eq!(transport.window.available_permits(), 0);

        // Written, in its request's framing, it does: the request that
        // waited is passed on, and takes the place.
        let replies = read_replies(&mut client, 1).await;
        assert_eq!(replies[0].0, Framing::ContentLength);
        assert_eq!(replies[0].1["id"], json!(1));
        sent.await.unwrap().unwrap();
        assert_eq!(request_id(&transport.receive().await.unwrap()), last + 1);
        assert_eq!(transport.requests.len(), MAX_REQUESTS_IN_FLIGHT);
        assert_eq!(transport.window.available_permits(), 0);
    }

    #[tokio::test]
    async fn a_cancellation_is_passed_on_with_every_place_taken_and_frees_one() {
        let last = MAX_REQUESTS_IN_FLIGHT as i64;
        let input = [
            pings(MAX_REQUESTS_IN_FLIGHT),
            line(&cancel(2)),
            line(&ping(last + 1)),
            line(&ping(last + 2)),
        ]
        .concat();
        let (mut stdin, read) = tokio::io::duplex(input.len());
        let (_client, server) = tokio::io::duplex(64 * 1024);
        let (_, write) = tokio::io::split(server);
        let mut transport = StdioTransport::new(read, write);
        stdin.write_all(&input).await.unwrap();
        for id in 1..=last {
            assert_eq!(request_id(&transport.receive().await.unwrap()), id);
        }
        // Not a request, so it waits for no place.
        let cancelled = transport.receive().await.unwrap();
        assert!(
            matches!(cancelled, JsonRpcMessage::Notification(_)),
            "{cancelled:?}"
        );
        // The place of the request it cancels goes to the next request,
        // and the one after that waits.
        assert_eq!(request_id(&transport.receive().await.unwrap()), last + 1);
        let waiting = tokio::time::timeout(Duration::from_millis(50), transport.receive()).await;
        assert!(waiting.is_err(), "{waiting:?}");
        assert_eq!(transport.held.len(), 1);
    }

    /// A transport over `read` and `write`, under `budget` if there is one.
    fn under<R, W>(read: R, write: W, budget: &Option<Budget>) -> StdioTransport<R, W>
    where
        R: AsyncRead + Send + Unpin,
        W: AsyncWrite + Send + Unpin + 'static,
    {
        let transport = StdioTransport::new(read, write);
        match budget {
            Some(budget) => transport.with_budget(budget.clone()),
            None => transport,
        }
    }

    #[tokio::test]
    async fn a_cancellation_behind_requests_held_back_is_acted_on_and_frees_a_place() {
        let last = MAX_REQUESTS_IN_FLIGHT as i64;
        // Without a budget, and under one, as the server runs.
        for budget in [None, Some(Budget::new())] {
            let input = [pings(MAX_REQUESTS_IN_FLIGHT + 2), line(&cancel(2))].concat();
            let (mut stdin, read) = tokio::io::duplex(input.len());
            let (_client, server) = tokio::io::duplex(64 * 1024);
            let (_, write) = tokio::io::split(server);
            let mut transport = under(read, write, &budget);
            stdin.write_all(&input).await.unwrap();
            for id in 1..=last {
                assert_eq!(request_id(&transport.receive().await.unwrap()), id);
            }
            // Two requests wait for a place, and the cancellation behind
            // them is acted on all the same: passed on without a budget,
            // taken here under one.
            let mut next = tokio::time::timeout(Duration::from_secs(5), transport.receive())
                .await
                .expect("a cancellation behind requests held back is acted on")
                .unwrap();
            if budget.is_none() {
                assert!(matches!(next, JsonRpcMessage::Notification(_)), "{next:?}");
                next = transport.receive().await.unwrap();
            }
            // The place it frees goes to the older of the two, and the
            // other still waits.
            assert_eq!(request_id(&next), last + 1);
            let waiting =
                tokio::time::timeout(Duration::from_millis(50), transport.receive()).await;
            assert!(waiting.is_err(), "{waiting:?}");
            assert_eq!(transport.held.len(), 1);
            assert_eq!(transport.held_bytes, line(&ping(last + 2)).len());
        }
    }

    #[tokio::test]
    async fn a_request_cancelled_while_it_is_held_back_is_never_passed_on_or_answered() {
        let last = MAX_REQUESTS_IN_FLIGHT as i64;
        for budget in [None, Some(Budget::new())] {
            let input = [pings(MAX_REQUESTS_IN_FLIGHT + 2), line(&cancel(last + 1))].concat();
            let (mut stdin, read) = tokio::io::duplex(input.len());
            let (mut client, server) = tokio::io::duplex(64 * 1024);
            let (_, write) = tokio::io::split(server);
            let mut transport = under(read, write, &budget);
            stdin.write_all(&input).await.unwrap();
            for id in 1..=last {
                assert_eq!(request_id(&transport.receive().await.unwrap()), id);
            }
            // The cancellation is taken here, with the request it names: no
            // place was freed, so the other one still waits.
            let waiting =
                tokio::time::timeout(Duration::from_millis(50), transport.receive()).await;
            assert!(waiting.is_err(), "{waiting:?}");
            assert_eq!(transport.held.len(), 1);
            assert_eq!(transport.held_bytes, line(&ping(last + 2)).len());
            // The next place goes to it, and nothing answers the cancelled
            // one, which took no place under the budget either.
            transport.send(reply(1)).await.unwrap();
            assert_eq!(request_id(&transport.receive().await.unwrap()), last + 2);
            assert!(transport.held.is_empty());
            assert_eq!(transport.held_bytes, 0);
            assert!(transport.pending.is_none());
            let replies = read_replies(&mut client, 1).await;
            assert_eq!(replies[0].1["id"], json!(1));
            assert_eq!(transport.requests.len(), MAX_REQUESTS_IN_FLIGHT);
            if let Some(budget) = &budget {
                assert_eq!(budget.free(), MAX_RUNNING_HANDLERS - MAX_REQUESTS_IN_FLIGHT);
            }
        }
    }

    #[tokio::test]
    async fn a_stream_closed_behind_requests_held_back_ends_once_they_are_passed_on() {
        let last = MAX_REQUESTS_IN_FLIGHT as i64;
        // A header block that cannot be used, behind two requests that wait
        // for a place.
        let input = [
            pings(MAX_REQUESTS_IN_FLIGHT + 2),
            b"Content-Length: abc\r\n\r\n".to_vec(),
        ]
        .concat();
        let (mut stdin, read) = tokio::io::duplex(input.len());
        let (mut client, server) = tokio::io::duplex(64 * 1024);
        let (_, write) = tokio::io::split(server);
        let mut transport = StdioTransport::new(read, write);
        stdin.write_all(&input).await.unwrap();
        for id in 1..=last {
            assert_eq!(request_id(&transport.receive().await.unwrap()), id);
        }
        // It is answered, and the stream closed, but its end is not
        // reported while requests still wait.
        let waiting = tokio::time::timeout(Duration::from_millis(50), transport.receive()).await;
        assert!(waiting.is_err(), "{waiting:?}");
        assert!(transport.closed);
        assert_eq!(transport.held.len(), 2);
        let replies = read_replies(&mut client, 1).await;
        assert_eq!(replies[0].1["error"]["code"], json!(PARSE_ERROR));
        // They are passed on in order as places free, and then it ends.
        for id in 1..=2 {
            transport.send(reply(id)).await.unwrap();
            assert_eq!(request_id(&transport.receive().await.unwrap()), last + id);
        }
        assert!(transport.receive().await.is_none());
    }

    #[tokio::test]
    async fn a_request_cancelled_under_a_budget_frees_its_place_in_flight_and_keeps_the_budgets() {
        let budget = Budget::new();
        let last = MAX_REQUESTS_IN_FLIGHT as i64;
        let input = [
            pings(MAX_REQUESTS_IN_FLIGHT),
            line(&cancel(2)),
            line(&ping(last + 1)),
        ]
        .concat();
        let (mut stdin, read) = tokio::io::duplex(input.len());
        let (_client, server) = tokio::io::duplex(64 * 1024);
        let (_, write) = tokio::io::split(server);
        let mut transport = StdioTransport::new(read, write).with_budget(budget.clone());
        stdin.write_all(&input).await.unwrap();
        for id in 1..=last {
            assert_eq!(request_id(&transport.receive().await.unwrap()), id);
        }
        // The cancellation is taken here, not passed on: the request after
        // it has the place of the one it cancels, whose handler still
        // counts under the budget.
        assert_eq!(request_id(&transport.receive().await.unwrap()), last + 1);
        assert_eq!(transport.window.available_permits(), 0);
        assert_eq!(
            budget.free(),
            MAX_RUNNING_HANDLERS - MAX_REQUESTS_IN_FLIGHT - 1
        );
    }

    #[tokio::test]
    async fn a_reply_is_encoded_only_when_it_is_its_turn_to_be_written() {
        let input = pings(3);
        // Room for part of a reply only, and nobody reading it yet.
        let (mut client, server) = tokio::io::duplex(8);
        let (_, write) = tokio::io::split(server);
        let mut transport = StdioTransport::new(input.as_slice(), write);
        for _ in 0..3 {
            transport.receive().await.unwrap();
        }
        let encoded = || ENCODED.with(std::cell::Cell::get);
        let before = encoded();
        let sends: Vec<_> = (1..=3)
            .map(|id| tokio::spawn(transport.send(reply(id))))
            .collect();
        tokio::time::sleep(Duration::from_millis(50)).await;
        // One is part written; the two behind it wait as results.
        assert_eq!(encoded() - before, 1);
        assert!(sends.iter().all(|send| !send.is_finished()));

        let replies = read_replies(&mut client, 3).await;
        for send in sends {
            send.await.unwrap().unwrap();
        }
        assert_eq!(encoded() - before, 3);
        // Each is answered once, whole and in its request's framing, in
        // whichever order the sends reached the writer.
        let mut ids: Vec<_> = replies
            .iter()
            .map(|(framing, reply)| {
                assert_eq!(*framing, Framing::Ndjson, "{reply}");
                assert!(reply["result"].is_object(), "{reply}");
                reply["id"].as_i64().expect("a numeric id")
            })
            .collect();
        ids.sort_unstable();
        assert_eq!(ids, [1, 2, 3]);
        assert_eq!(transport.window.available_permits(), MAX_REQUESTS_IN_FLIGHT);
    }

    /// A reply to the request `id` whose JSON is longer than the limit.
    fn too_long(id: i64) -> ServerJsonRpcMessage {
        let text = rmcp::model::ContentBlock::text("x".repeat(MAX_MESSAGE_BYTES));
        let result = rmcp::model::CallToolResult::success(vec![text]);
        ServerJsonRpcMessage::response(ServerResult::CallToolResult(result), RequestId::Number(id))
    }

    #[tokio::test]
    async fn a_reply_longer_than_the_message_limit_is_answered_with_an_error_in_its_place() {
        for framing in [Framing::Ndjson, Framing::ContentLength] {
            let input = match framing {
                Framing::Ndjson => [line(&ping(1)), line(&ping(2))].concat(),
                Framing::ContentLength => [framed(&ping(1)), framed(&ping(2))].concat(),
            };
            let (mut client, server) = tokio::io::duplex(64 * 1024);
            let (_, write) = tokio::io::split(server);
            let mut transport = StdioTransport::new(input.as_slice(), write);
            transport.receive().await.unwrap();
            transport.receive().await.unwrap();
            // What is written is the error, which fits the pipe. The reply
            // itself would not, and its send would wait on the client.
            tokio::time::timeout(Duration::from_secs(30), transport.send(too_long(1)))
                .await
                .expect("the send waited on the client: the reply was sent, not the error")
                .unwrap();
            transport.send(reply(2)).await.unwrap();
            let replies = read_replies(&mut client, 2).await;
            assert_eq!(replies[0].0, framing);
            assert_eq!(replies[0].1["id"], json!(1));
            assert_eq!(replies[0].1["error"]["code"], json!(-32603));
            assert_eq!(replies[0].1["error"]["data"], json!(REPLY_TOO_LONG));
            // The stream goes on, and the request's place is free again.
            assert_eq!(replies[1].1["id"], json!(2));
            assert_eq!(transport.window.available_permits(), MAX_REQUESTS_IN_FLIGHT);
        }
    }

    /// A reply to the request `id` whose JSON is `len` bytes.
    fn reply_of(id: i64, len: usize) -> ServerJsonRpcMessage {
        let reply = |pad: usize| {
            let text = rmcp::model::ContentBlock::text("x".repeat(pad));
            let result = rmcp::model::CallToolResult::success(vec![text]);
            ServerJsonRpcMessage::response(
                ServerResult::CallToolResult(result),
                RequestId::Number(id),
            )
        };
        let envelope = serde_json::to_vec(&reply(0)).unwrap().len();
        reply(len - envelope)
    }

    #[test]
    fn the_largest_reply_sent_is_one_its_reader_takes_and_one_byte_more_is_answered_with_the_error()
    {
        // A line counts with its newline, so its JSON is a byte shorter
        // than a framed body.
        for (framing, largest) in [
            (Framing::Ndjson, MAX_MESSAGE_BYTES - 1),
            (Framing::ContentLength, MAX_MESSAGE_BYTES),
        ] {
            // Sent whole, and read by a reader with the same limit.
            let frame = encode_reply(reply_of(1, largest), framing).unwrap();
            let Decoded::Message {
                body,
                end,
                framing: read_as,
            } = decode(&frame, Cursor::START)
            else {
                panic!("{framing:?}: the largest reply sent is over the limit where it is read");
            };
            assert_eq!((read_as, body.len(), end), (framing, largest, frame.len()));
            if framing == Framing::Ndjson {
                assert_eq!(frame.len(), MAX_MESSAGE_BYTES);
            }

            // One byte more, and the error stands in.
            let frame = encode_reply(reply_of(1, largest + 1), framing).unwrap();
            let replies = messages_in(&frame);
            assert_eq!(replies.len(), 1, "{framing:?}");
            assert_eq!(replies[0].0, framing);
            assert_eq!(replies[0].1["id"], json!(1), "{framing:?}");
            assert_eq!(replies[0].1["error"]["code"], json!(-32603), "{framing:?}");
            assert_eq!(
                replies[0].1["error"]["data"],
                json!(REPLY_TOO_LONG),
                "{framing:?}"
            );
        }
    }

    #[tokio::test]
    async fn rmcps_reader_counts_the_newline_of_a_line_toward_the_limit_too() {
        // What the limit on the JSON of a line goes by: a client reading
        // with `rmcp` drops a line that is over the limit by its newline
        // alone, and takes one at the limit with it.
        let input = [
            sized_line(1, MAX_MESSAGE_BYTES + 1),
            sized_line(2, MAX_MESSAGE_BYTES),
        ]
        .concat();
        let mut reader = rmcp::transport::async_rw::AsyncRwTransport::<RoleServer, _, _>::new(
            input.as_slice(),
            Vec::new(),
        );
        assert_eq!(request_id(&reader.receive().await.unwrap()), 2);
        assert!(reader.receive().await.is_none());
    }

    #[test]
    fn a_message_longer_than_the_limit_is_not_encoded_past_it() {
        // A line at the limit to the byte, newline included, and one byte
        // over.
        let notification = |pad: usize| {
            ServerJsonRpcMessage::notification(
                rmcp::model::ServerNotification::ResourceUpdatedNotification(
                    rmcp::model::ResourceUpdatedNotification::new(
                        rmcp::model::ResourceUpdatedNotificationParam::new("x".repeat(pad)),
                    ),
                ),
            )
        };
        let envelope = encode(&notification(0), Framing::Ndjson).unwrap().len();
        let fits = encode(&notification(MAX_MESSAGE_BYTES - envelope), Framing::Ndjson).unwrap();
        assert_eq!(fits.len(), MAX_MESSAGE_BYTES);
        let error = encode(
            &notification(MAX_MESSAGE_BYTES - envelope + 1),
            Framing::Ndjson,
        )
        .unwrap_err();
        assert!(error.is_io(), "{error}");
        // No reply stands in for a message that answers no request.
        let sent = encode_reply(
            notification(MAX_MESSAGE_BYTES - envelope + 1),
            Framing::Ndjson,
        );
        assert_eq!(sent.unwrap_err().kind(), io::ErrorKind::InvalidData);
        // The buffer a message is encoded into takes the limit and refuses
        // the write that would pass it, so nothing over it is ever held.
        let mut limited = Limited {
            bytes: Vec::new(),
            limit: MAX_MESSAGE_BYTES,
        };
        io::Write::write_all(&mut limited, &vec![b'x'; MAX_MESSAGE_BYTES]).unwrap();
        let over = io::Write::write(&mut limited, b"x").unwrap_err();
        assert_eq!(over.kind(), io::ErrorKind::InvalidData);
        assert_eq!(limited.bytes.len(), MAX_MESSAGE_BYTES);
    }

    /// A transport over `input`, whose end it sees, writing to a stdout
    /// with room for `room` bytes that `client` reads.
    fn ended(
        input: &[u8],
        room: usize,
    ) -> (
        StdioTransport<&[u8], tokio::io::WriteHalf<tokio::io::DuplexStream>>,
        tokio::io::DuplexStream,
    ) {
        let (client, server) = tokio::io::duplex(room);
        let (_, write) = tokio::io::split(server);
        (StdioTransport::new(input, write), client)
    }

    #[tokio::test(start_paused = true)]
    async fn the_end_of_input_behind_a_reply_of_its_own_stuck_on_an_unread_stdout_ends_the_stream()
    {
        for framing in [Framing::Ndjson, Framing::ContentLength] {
            // Input the transport answers itself: not JSON, and the repeat
            // of an id.
            let encode = |json: &str| match framing {
                Framing::Ndjson => line(json),
                Framing::ContentLength => framed(json),
            };
            for input in [
                encode("not json"),
                [encode(&ping(1)), encode(&ping(1))].concat(),
            ] {
                let (mut transport, _client) = ended(&input, 8);
                let started = tokio::time::Instant::now();
                let mut passed_on = 0;
                while transport.receive().await.is_some() {
                    passed_on += 1;
                }
                // Given up once stdout took nothing for the grace, not before.
                assert!(passed_on <= 1, "{passed_on}");
                assert!(transport.pending.is_some());
                let waited = started.elapsed();
                assert!(waited >= EOF_STDOUT_GRACE, "{waited:?}");
                assert!(
                    waited < EOF_STDOUT_GRACE + Duration::from_secs(1),
                    "{waited:?}"
                );
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_reply_of_its_own_stuck_at_the_end_of_input_is_written_to_a_client_that_reads_late() {
        let input = [line("not json"), line(&ping(1))].concat();
        let (mut transport, mut client) = ended(&input, 8);
        let reader = tokio::spawn(async move {
            // Later than the stream would be given up, were it not for the
            // writes that restart the grace: slowly, a byte at a time.
            tokio::time::sleep(EOF_STDOUT_GRACE - Duration::from_secs(1)).await;
            let mut out = Vec::new();
            let mut byte = [0];
            while client.read(&mut byte).await.unwrap() > 0 {
                out.push(byte[0]);
                if byte[0] == b'\n' {
                    break;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            out
        });
        // The request behind the reply is passed on once it is written.
        assert_eq!(request_id(&transport.receive().await.unwrap()), 1);
        assert!(transport.pending.is_none());
        let out = reader.await.unwrap();
        let replies = messages_in(&out);
        assert_eq!(replies.len(), 1, "{replies:?}");
        assert_eq!(replies[0].1["error"]["code"], json!(PARSE_ERROR));
        assert!(transport.receive().await.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn the_end_of_input_with_every_place_taken_and_nothing_written_ends_the_stream() {
        // With a request held back for a place, and with none: the input
        // ends exactly at the last request that found one.
        for held in [1, 0] {
            let input = pings(MAX_REQUESTS_IN_FLIGHT + held);
            let (mut transport, _client) = ended(&input, 64 * 1024);
            for _ in 0..MAX_REQUESTS_IN_FLIGHT {
                transport.receive().await.unwrap();
            }
            let started = tokio::time::Instant::now();
            assert!(transport.receive().await.is_none());
            let waited = started.elapsed();
            if held == 1 {
                // No handler finished within the grace to make room.
                assert!(waited >= EOF_STDOUT_GRACE, "{waited:?}");
                assert!(
                    waited < EOF_STDOUT_GRACE + Duration::from_secs(1),
                    "{waited:?}"
                );
                assert_eq!(transport.held.len(), 1);
            } else {
                // All of the input is passed on: nothing to wait for.
                assert_eq!(waited, Duration::ZERO);
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_held_back_at_the_end_of_input_is_passed_on_when_a_reply_is_written_in_time()
    {
        let last = MAX_REQUESTS_IN_FLIGHT as i64;
        let input = pings(MAX_REQUESTS_IN_FLIGHT + 2);
        let (mut transport, mut client) = ended(&input, 64 * 1024);
        for _ in 0..MAX_REQUESTS_IN_FLIGHT {
            transport.receive().await.unwrap();
        }
        // A handler finishes within the grace, twice over: each reply
        // written restarts it.
        for id in 1..=2 {
            let held = tokio::time::timeout(
                EOF_STDOUT_GRACE - Duration::from_secs(1),
                transport.receive(),
            )
            .await;
            assert!(held.is_err(), "{held:?}");
            transport.send(reply(id)).await.unwrap();
            assert_eq!(request_id(&transport.receive().await.unwrap()), last + id);
        }
        assert_eq!(read_replies(&mut client, 2).await.len(), 2);
        // With all of the input passed on, its end is reported at once.
        let started = tokio::time::Instant::now();
        assert!(transport.receive().await.is_none());
        assert_eq!(started.elapsed(), Duration::ZERO);
    }

    /// A stream that, like tokio's stdout, takes all of a write at once and
    /// the next one, or a flush, only when a reader has taken all of that:
    /// `rate` bytes a second.
    struct WholeWrites {
        rate: usize,
        taken: Option<Pin<Box<tokio::time::Sleep>>>,
    }

    impl WholeWrites {
        /// Whether what was last written has been read.
        fn poll_read_out(&mut self, cx: &mut Context<'_>) -> Poll<()> {
            if let Some(taken) = &mut self.taken {
                std::task::ready!(taken.as_mut().poll(cx));
                self.taken = None;
            }
            Poll::Ready(())
        }
    }

    impl AsyncWrite for WholeWrites {
        fn poll_write(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            std::task::ready!(self.poll_read_out(cx));
            let reading = Duration::from_secs_f64(buf.len() as f64 / self.rate as f64);
            self.taken = Some(Box::pin(tokio::time::sleep(reading)));
            Poll::Ready(Ok(buf.len()))
        }

        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            self.poll_read_out(cx).map(Ok)
        }

        fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            self.poll_flush(cx)
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_reply_read_slowly_from_a_stdout_that_takes_writes_whole_still_counts_as_progress() {
        let last = MAX_REQUESTS_IN_FLIGHT as i64;
        let input = pings(MAX_REQUESTS_IN_FLIGHT + 1);
        // Read at a write's worth a second: well within the grace for each
        // write, and several times the grace for the reply as a whole.
        let stdout = WholeWrites {
            rate: MAX_WRITE_BYTES,
            taken: None,
        };
        let mut transport = StdioTransport::new(input.as_slice(), stdout);
        for _ in 0..MAX_REQUESTS_IN_FLIGHT {
            transport.receive().await.unwrap();
        }
        let text = rmcp::model::ContentBlock::text("x".repeat(16 * MAX_WRITE_BYTES));
        let result = rmcp::model::CallToolResult::success(vec![text]);
        let big = ServerJsonRpcMessage::response(
            ServerResult::CallToolResult(result),
            RequestId::Number(1),
        );
        let sent = tokio::spawn(transport.send(big));

        // The request held back at the end of the input is passed on once
        // the reply is read, however long that takes as a whole.
        let started = tokio::time::Instant::now();
        assert_eq!(request_id(&transport.receive().await.unwrap()), last + 1);
        assert!(
            started.elapsed() > 2 * EOF_STDOUT_GRACE,
            "{:?}",
            started.elapsed()
        );
        sent.await.unwrap().unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn input_past_the_places_in_flight_is_held_and_read_ahead_up_to_their_bounds_and_no_further(
    ) {
        // Every place taken, then far more requests than are held back
        // and read ahead.
        let mut input = pings(MAX_REQUESTS_IN_FLIGHT);
        let request = line(&ping(0));
        let flood = request.repeat(4 * (MAX_HELD_BYTES + MAX_READ_AHEAD_BYTES) / request.len());
        input.extend(&flood);
        let (mut stdin, read) = tokio::io::duplex(1024);
        let (_client, server) = tokio::io::duplex(64 * 1024);
        let (_, write) = tokio::io::split(server);
        let mut transport = StdioTransport::new(read, write);
        let writer = tokio::spawn(async move {
            stdin.write_all(&input).await.unwrap();
            stdin
        });
        for _ in 0..MAX_REQUESTS_IN_FLIGHT {
            transport.receive().await.unwrap();
        }
        // The clock is paused: the wait ends once nothing more can be read.
        let waiting = tokio::time::timeout(Duration::from_millis(200), transport.receive()).await;
        assert!(waiting.is_err(), "{waiting:?}");
        // Requests are held back up to their bound, the one that reaches
        // it included.
        assert!(
            transport.held_bytes >= MAX_HELD_BYTES,
            "{}",
            transport.held_bytes
        );
        assert!(
            transport.held_bytes < MAX_HELD_BYTES + request.len(),
            "{}",
            transport.held_bytes
        );
        assert_eq!(transport.held.len(), transport.held_bytes / request.len());
        // Then input is read, undecoded, up to its bound, give or take one
        // read, and the rest left in the pipe: the client's writes block.
        assert!(
            transport.buf.len() >= MAX_READ_AHEAD_BYTES,
            "{}",
            transport.buf.len()
        );
        assert!(
            transport.buf.len() < MAX_READ_AHEAD_BYTES + 16 * 1024,
            "{}",
            transport.buf.len()
        );
        assert!(!writer.is_finished());
        assert!(!transport.eof);
    }

    #[tokio::test(start_paused = true)]
    async fn the_first_request_past_the_places_in_flight_is_read_within_the_read_ahead_until_a_place_frees(
    ) {
        // Every place taken, then a request several times the read-ahead,
        // with none held back before it.
        let last = MAX_REQUESTS_IN_FLIGHT as i64;
        let long = sized_line(last + 1, 4 * MAX_READ_AHEAD_BYTES);
        let input = [pings(MAX_REQUESTS_IN_FLIGHT), long.clone()].concat();
        let (mut stdin, read) = tokio::io::duplex(1024);
        let (_client, server) = tokio::io::duplex(64 * 1024);
        let (_, write) = tokio::io::split(server);
        let mut transport = StdioTransport::new(read, write);
        let writer = tokio::spawn(async move {
            stdin.write_all(&input).await.unwrap();
            stdin
        });
        for id in 1..=last {
            assert_eq!(request_id(&transport.receive().await.unwrap()), id);
        }
        // The clock is paused: the wait ends once nothing more can be read.
        let waiting = tokio::time::timeout(Duration::from_millis(200), transport.receive()).await;
        assert!(waiting.is_err(), "{waiting:?}");
        // It is read up to the read-ahead, give or take one read, not
        // whole to be held back: the rest is left in the pipe.
        assert!(transport.held.is_empty());
        assert!(
            transport.buf.len() >= MAX_READ_AHEAD_BYTES,
            "{}",
            transport.buf.len()
        );
        assert!(
            transport.buf.len() < MAX_READ_AHEAD_BYTES + 16 * 1024,
            "{}",
            transport.buf.len()
        );
        assert!(!writer.is_finished());

        // A reply written frees a place: the request is read on, and
        // passed on whole under that place.
        transport.send(reply(1)).await.unwrap();
        let passed_on = transport.receive().await.unwrap();
        assert_eq!(request_id(&passed_on), last + 1);
        assert_eq!(
            serde_json::to_vec(&passed_on).unwrap().len(),
            long.len() - 1
        );
        assert!(transport.buf.is_empty());
        assert_eq!(transport.window.available_permits(), 0);
        writer.await.unwrap();
    }

    #[tokio::test]
    async fn a_request_past_the_id_byte_budget_is_answered_busy_until_a_reply_makes_room() {
        // Four framed requests whose string ids fill the budget between
        // them, then a newline-delimited one whose one-byte id is over it.
        let quarter = MAX_OUTSTANDING_ID_BYTES / 4;
        let big = |n: usize| format!("{n}{}", "x".repeat(quarter - 1));
        let request = |id: &str| format!(r#"{{"jsonrpc":"2.0","id":"{id}","method":"ping"}}"#);
        let mut input = Vec::new();
        for n in 1..=4 {
            input.extend(framed(&request(&big(n))));
        }
        input.extend(line(&request("5")));
        let (mut stdin, read) = tokio::io::duplex(input.len());
        let (mut client, server) = tokio::io::duplex(64 * 1024);
        let (_, write) = tokio::io::split(server);
        let mut transport = StdioTransport::new(read, write);
        stdin.write_all(&input).await.unwrap();
        for _ in 1..=4 {
            transport.receive().await.unwrap();
        }
        assert_eq!(transport.id_bytes, MAX_OUTSTANDING_ID_BYTES);
        let waiting = tokio::time::timeout(Duration::from_millis(50), transport.receive()).await;
        assert!(waiting.is_err(), "{waiting:?}");
        assert_eq!(transport.requests.len(), 4);
        let replies = read_replies(&mut client, 1).await;
        assert_eq!(replies[0].0, Framing::Ndjson);
        assert_eq!(replies[0].1["id"], json!("5"));
        assert_eq!(replies[0].1["error"]["code"], json!(SERVER_BUSY.0));

        // The reply to the first request frees its id's bytes.
        let answered = ServerJsonRpcMessage::response(
            ServerResult::empty(()),
            RequestId::String(big(1).into()),
        );
        transport.send(answered).await.unwrap();
        let replies = read_replies(&mut client, 1).await;
        assert_eq!(replies[0].0, Framing::ContentLength);
        assert_eq!(replies[0].1["id"], json!(big(1)));
        assert_eq!(transport.id_bytes, MAX_OUTSTANDING_ID_BYTES - quarter);
        stdin.write_all(&line(&request("6"))).await.unwrap();
        let JsonRpcMessage::Request(admitted) = transport.receive().await.unwrap() else {
            panic!("not a request");
        };
        assert_eq!(admitted.id, RequestId::String("6".into()));
        assert_eq!(transport.requests.len(), 4);
        assert_eq!(transport.id_bytes, MAX_OUTSTANDING_ID_BYTES - quarter + 1);
    }

    #[tokio::test]
    async fn a_request_repeating_an_outstanding_id_is_answered_invalid_and_takes_no_room() {
        // A request in one framing, then more repeats of its id than there
        // are places in flight in the other, with a fresh request among
        // them and one after them. The string id makes the budget's bytes
        // visible.
        let repeats = 4 * MAX_REQUESTS_IN_FLIGHT;
        let request = |id: &str| format!(r#"{{"jsonrpc":"2.0","id":"{id}","method":"ping"}}"#);
        let answer = |id: &str| {
            ServerJsonRpcMessage::response(ServerResult::empty(()), RequestId::String(id.into()))
        };
        for (original, other) in [
            (Framing::ContentLength, Framing::Ndjson),
            (Framing::Ndjson, Framing::ContentLength),
        ] {
            let encode = |json: &str, framing| match framing {
                Framing::Ndjson => line(json),
                Framing::ContentLength => framed(json),
            };
            let mut input = encode(&request("a"), original);
            for n in 0..=repeats {
                if n == repeats / 2 {
                    input.extend(encode(&ping(2), other));
                }
                input.extend(encode(&request("a"), other));
            }
            input.extend(encode(&ping(3), other));
            let (mut stdin, read) = tokio::io::duplex(input.len());
            let (mut client, server) = tokio::io::duplex(1 << 20);
            let (_, write) = tokio::io::split(server);
            let mut transport = StdioTransport::new(read, write);
            stdin.write_all(&input).await.unwrap();
            transport.receive().await.unwrap();
            assert_eq!(request_id(&transport.receive().await.unwrap()), 2);
            assert_eq!(request_id(&transport.receive().await.unwrap()), 3);
            let waiting =
                tokio::time::timeout(Duration::from_millis(50), transport.receive()).await;
            assert!(waiting.is_err(), "{waiting:?}");
            assert_eq!(
                transport.requests,
                [
                    (RequestId::String("a".into()), original),
                    (RequestId::Number(2), other),
                    (RequestId::Number(3), other),
                ]
            );
            assert_eq!(transport.id_bytes, 1);
            let replies = read_replies(&mut client, repeats + 1).await;
            for (framing, reply) in &replies {
                assert_eq!(*framing, other, "{reply}");
                assert_eq!(reply["id"], json!("a"), "{reply}");
                assert_eq!(reply["error"]["code"], json!(INVALID_REQUEST), "{reply}");
                assert_eq!(
                    reply["error"]["message"],
                    json!("Duplicate request id"),
                    "{reply}"
                );
            }

            // The repeats changed nothing: the original is answered in its
            // own framing, not the one last seen, and so is the fresh one.
            transport.send(reply(3)).await.unwrap();
            transport.send(answer("a")).await.unwrap();
            let replies = read_replies(&mut client, 2).await;
            assert_eq!(replies[0].0, other);
            assert_eq!(replies[0].1["id"], json!(3));
            assert_eq!(replies[1].0, original);
            assert_eq!(replies[1].1["id"], json!("a"));

            // An id is free again once its request is answered or cancelled.
            let reuse = [
                encode(&request("a"), other),
                encode(&cancel(2), other),
                encode(&ping(2), original),
            ]
            .concat();
            stdin.write_all(&reuse).await.unwrap();
            transport.receive().await.unwrap();
            transport.receive().await.unwrap();
            assert_eq!(request_id(&transport.receive().await.unwrap()), 2);
            assert_eq!(
                transport.requests,
                [
                    (RequestId::String("a".into()), other),
                    (RequestId::Number(2), original),
                ]
            );
            assert_eq!(transport.id_bytes, 1);
        }
    }

    /// The place riding on `message`, a request taken under a budget.
    fn admission_of(message: &ClientJsonRpcMessage) -> Admission {
        let JsonRpcMessage::Request(request) = message else {
            panic!("not a request: {message:?}");
        };
        request
            .request
            .extensions()
            .get::<Admission>()
            .unwrap()
            .clone()
    }

    #[tokio::test]
    async fn a_cancelled_request_keeps_its_place_and_id_until_its_reply_comes_back_to_be_dropped() {
        let budget = Budget::new();
        let input = [
            line(&ping(1)),
            line(&ping(2)),
            framed(&cancel(1)),
            line(&cancel(1)),
            line(&ping(1)),
            line(&ping(3)),
        ]
        .concat();
        let (mut stdin, read) = tokio::io::duplex(1024);
        let (mut client, server) = tokio::io::duplex(64 * 1024);
        let (_, write) = tokio::io::split(server);
        let mut transport = StdioTransport::new(read, write).with_budget(budget.clone());
        stdin.write_all(&input).await.unwrap();
        let first = transport.receive().await.unwrap();
        let handler = admission_of(&first);
        let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seen = Arc::clone(&cancelled);
        handler.on_cancel(move || seen.store(true, std::sync::atomic::Ordering::SeqCst));
        assert_eq!(request_id(&transport.receive().await.unwrap()), 2);

        // Neither cancellation is passed on, but the request is cancelled
        // through its place; the repeat of its id is refused, and the next
        // request passed on.
        assert_eq!(request_id(&transport.receive().await.unwrap()), 3);
        assert!(cancelled.load(std::sync::atomic::Ordering::SeqCst));
        let replies = read_replies(&mut client, 1).await;
        assert_eq!(replies[0].1["id"], json!(1));
        assert_eq!(
            replies[0].1["error"]["message"],
            json!("Duplicate request id")
        );
        assert_eq!(
            transport
                .requests
                .iter()
                .map(|(id, _)| id.clone())
                .collect::<Vec<_>>(),
            [RequestId::Number(2), RequestId::Number(3)]
        );

        // The handler finishing gives back no place: the transport holds it
        // until the reply comes back, then drops the reply unwritten.
        drop(first);
        drop(handler);
        assert_eq!(budget.free(), MAX_RUNNING_HANDLERS - 3);
        transport.send(reply(1)).await.unwrap();
        assert_eq!(budget.free(), MAX_RUNNING_HANDLERS - 2);
        transport.send(reply(2)).await.unwrap();
        assert_eq!(budget.free(), MAX_RUNNING_HANDLERS - 1);
        let replies = read_replies(&mut client, 1).await;
        assert_eq!(replies[0].1["id"], json!(2));
        assert!(replies[0].1["result"].is_object(), "{}", replies[0].1);

        // The id is free again.
        stdin.write_all(&line(&ping(1))).await.unwrap();
        assert_eq!(request_id(&transport.receive().await.unwrap()), 1);
    }

    #[tokio::test]
    async fn a_cancelled_string_id_counts_toward_the_id_byte_budget_until_its_reply_is_dropped() {
        let request = |id: &str| format!(r#"{{"jsonrpc":"2.0","id":"{id}","method":"ping"}}"#);
        let cancel = |id: &str| {
            format!(
                r#"{{"jsonrpc":"2.0","method":"notifications/cancelled","params":{{"requestId":"{id}"}}}}"#
            )
        };
        let input = [line(&request("abc")), line(&cancel("abc")), line(&ping(1))].concat();
        let (_client, server) = tokio::io::duplex(64 * 1024);
        let (_, write) = tokio::io::split(server);
        let mut transport = StdioTransport::new(input.as_slice(), write).with_budget(Budget::new());
        transport.receive().await.unwrap();
        assert_eq!(transport.id_bytes, 3);
        assert_eq!(request_id(&transport.receive().await.unwrap()), 1);
        assert_eq!(transport.id_bytes, 3, "the cancelled id stopped counting");
        let dropped = ServerJsonRpcMessage::response(
            ServerResult::empty(()),
            RequestId::String("abc".into()),
        );
        transport.send(dropped).await.unwrap();
        assert_eq!(transport.id_bytes, 0);
    }

    #[tokio::test]
    async fn a_request_cancelled_once_its_result_is_returned_keeps_the_results_bytes_until_its_reply_is_dropped(
    ) {
        let budget = Budget::new();
        let (mut stdin, read) = tokio::io::duplex(1024);
        let (_client, server) = tokio::io::duplex(64 * 1024);
        let (_, write) = tokio::io::split(server);
        let mut transport = StdioTransport::new(read, write).with_budget(budget.clone());
        stdin.write_all(&line(&ping(1))).await.unwrap();
        let request = transport.receive().await.unwrap();
        // Its handler returns a large result: the bytes are taken, and the
        // handler is done, with the result on its way to the transport.
        let large = 4 << 20;
        budget.reserve(&admission_of(&request), large).await;
        drop(request);
        let left = MAX_RESULT_BYTES - large as usize;
        assert_eq!(budget.free_result_bytes(), left);

        // The cancellation gets here first. The request's place in flight
        // goes to the next request, and the bytes stay taken: the result
        // is still held, where no place counts it any more.
        let input = [line(&cancel(1)), line(&ping(2))].concat();
        stdin.write_all(&input).await.unwrap();
        assert_eq!(request_id(&transport.receive().await.unwrap()), 2);
        assert_eq!(
            transport.window.available_permits(),
            MAX_REQUESTS_IN_FLIGHT - 1
        );
        assert_eq!(budget.free_result_bytes(), left);

        // They are given back once the reply has come back and is dropped.
        transport.send(reply(1)).await.unwrap();
        assert_eq!(budget.free_result_bytes(), MAX_RESULT_BYTES);
        assert_eq!(budget.free(), MAX_RUNNING_HANDLERS - 1);
    }

    #[tokio::test]
    async fn closing_gives_up_replies_stuck_on_an_unread_stdout_and_their_places() {
        let budget = Budget::new();
        let input = [line(&ping(1)), line(&ping(2))].concat();
        // Too small for one reply, and never read.
        let (_client, server) = tokio::io::duplex(16);
        let (_, write) = tokio::io::split(server);
        let mut transport =
            StdioTransport::new(input.as_slice(), write).with_budget(budget.clone());
        transport.receive().await.unwrap();
        transport.receive().await.unwrap();
        assert!(transport.receive().await.is_none());
        let stuck = tokio::spawn(transport.send(reply(1)));
        let behind = tokio::spawn(transport.send(reply(2)));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!stuck.is_finished() && !behind.is_finished());
        assert_eq!(budget.free(), MAX_RUNNING_HANDLERS - 2);

        tokio::time::timeout(Duration::from_secs(5), transport.close())
            .await
            .expect("close waited on a reply stuck on stdout")
            .unwrap();
        for send in [stuck, behind] {
            let error = send.await.unwrap().unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::NotConnected, "{error}");
        }
        assert_eq!(budget.free(), MAX_RUNNING_HANDLERS);
    }

    /// A transport under `budget` that has passed on request 1, whose
    /// handler has returned a result of 100 bytes; the client, which reads
    /// nothing yet of a stdout with room for part of the reply only; and
    /// the stdin the transport reads, open for as long as it is kept.
    async fn answering(
        budget: &Budget,
    ) -> (
        StdioTransport<tokio::io::DuplexStream, tokio::io::WriteHalf<tokio::io::DuplexStream>>,
        tokio::io::DuplexStream,
        tokio::io::DuplexStream,
    ) {
        let (mut stdin, read) = tokio::io::duplex(1024);
        let (client, server) = tokio::io::duplex(8);
        let (_, write) = tokio::io::split(server);
        let mut transport = StdioTransport::new(read, write).with_budget(budget.clone());
        stdin.write_all(&line(&ping(1))).await.unwrap();
        let request = transport.receive().await.unwrap();
        budget.reserve(&admission_of(&request), 100).await;
        (transport, client, stdin)
    }

    /// Wait until every place under `budget` is free, or fail after 5 s.
    async fn until_free(budget: &Budget) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while budget.free() != MAX_RUNNING_HANDLERS {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("a place was kept once its frame was done with");
    }

    #[tokio::test]
    async fn a_frame_whose_send_is_dropped_part_way_is_finished_with_no_other_send_and_no_more_input(
    ) {
        let budget = Budget::new();
        let (mut transport, mut client, _stdin) = answering(&budget).await;
        let window = Arc::clone(&transport.window);
        let sent = transport.send(reply(1));
        // `receive` waits on a stdin that stays open and brings nothing,
        // and the send is dropped once part of its frame is written.
        let mut received = std::pin::pin!(transport.receive());
        let part_way = tokio::time::timeout(Duration::from_millis(50), async {
            tokio::join!(sent, &mut received)
        })
        .await;
        assert!(part_way.is_err());
        // The request keeps its places, and the bytes of its result, while
        // its frame is unfinished.
        assert_eq!(window.available_permits(), MAX_REQUESTS_IN_FLIGHT - 1);
        assert_eq!(budget.free(), MAX_RUNNING_HANDLERS - 1);
        assert_eq!(budget.free_result_bytes(), MAX_RESULT_BYTES - 100);

        // The client reads, and the whole frame arrives: `receive` still
        // waits, and nothing else is sent.
        let read = tokio::time::timeout(Duration::from_secs(5), read_replies(&mut client, 1));
        let replies = tokio::select! {
            replies = read => replies.expect("the rest of the frame was never written"),
            message = &mut received => panic!("received {message:?} of no input"),
        };
        assert_eq!(replies[0].0, Framing::Ndjson);
        assert_eq!(replies[0].1["id"], json!(1));
        assert!(replies[0].1["result"].is_object(), "{}", replies[0].1);
        // Written, the frame gives the places back.
        until_free(&budget).await;
        assert_eq!(window.available_permits(), MAX_REQUESTS_IN_FLIGHT);
        assert_eq!(budget.free_result_bytes(), MAX_RESULT_BYTES);
    }

    #[tokio::test]
    async fn a_frame_whose_send_was_dropped_part_way_is_given_up_with_the_transport() {
        // Closed, and dropped unclosed.
        for close in [true, false] {
            let budget = Budget::new();
            let (mut transport, mut client, _stdin) = answering(&budget).await;
            let part_way =
                tokio::time::timeout(Duration::from_millis(50), transport.send(reply(1))).await;
            assert!(part_way.is_err(), "{part_way:?}");
            assert_eq!(budget.free(), MAX_RUNNING_HANDLERS - 1);
            if close {
                tokio::time::timeout(Duration::from_secs(5), transport.close())
                    .await
                    .expect("close waited on a frame its send had left unfinished")
                    .unwrap();
            }
            drop(transport);
            // What was finishing the frame ends: the places are given
            // back, and stdout ends where the frame was left.
            until_free(&budget).await;
            let mut out = Vec::new();
            tokio::time::timeout(Duration::from_secs(5), client.read_to_end(&mut out))
                .await
                .expect("stdout was kept open")
                .unwrap();
            let frame = encode(&reply(1), Framing::Ndjson).unwrap();
            assert!(!out.is_empty() && out.len() < frame.len(), "{out:?}");
            assert!(frame.starts_with(&out), "{out:?}");
        }
    }

    const INITIALIZE: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"framing-test","version":"0"}}}"#;
    const INITIALIZED: &str = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
    const TOOLS_LIST: &str = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#;

    fn server() -> crate::AreteMcp {
        crate::AreteMcp::with_agents(
            crate::protocol_agent::ProtocolAgent::new(None),
            crate::sandbox::SandboxClient::from_values(None, None, None),
        )
    }

    /// Serve a session over in-memory streams that `input` opens: the first
    /// `count` replies, each with its framing.
    async fn serve(input: &[u8], count: usize) -> Vec<(Framing, Value)> {
        let (mut client, server_end) = tokio::io::duplex(1 << 20);
        let (read, write) = tokio::io::split(server_end);
        client.write_all(input).await.unwrap();
        let running = server()
            .serve(StdioTransport::new(read, write))
            .await
            .unwrap();
        let replies = read_replies(&mut client, count).await;
        drop(client);
        running.waiting().await.unwrap();
        replies
    }

    fn session(framing: Framing) -> Vec<u8> {
        [INITIALIZE, INITIALIZED, TOOLS_LIST]
            .into_iter()
            .flat_map(|json| match framing {
                Framing::Ndjson => line(json),
                Framing::ContentLength => framed(json),
            })
            .collect()
    }

    fn assert_handshake_and_tools(replies: &[(Framing, Value)], framing: Framing) {
        assert_eq!(replies.len(), 2, "{replies:?}");
        assert!(
            replies.iter().all(|(seen, _)| *seen == framing),
            "{replies:?}"
        );
        assert_eq!(replies[0].1["id"], json!(1));
        assert!(
            replies[0].1["result"]["serverInfo"].is_object(),
            "{replies:?}"
        );
        assert_eq!(replies[1].1["id"], json!(2));
        let tools = replies[1].1["result"]["tools"].as_array().unwrap();
        assert!(
            tools.iter().any(|tool| tool["name"] == "explore_stacks"),
            "{tools:?}"
        );
    }

    #[tokio::test]
    async fn serves_a_newline_delimited_session() {
        let replies = serve(&session(Framing::Ndjson), 2).await;
        assert_handshake_and_tools(&replies, Framing::Ndjson);
    }

    #[tokio::test]
    async fn serves_a_content_length_framed_session() {
        let replies = serve(&session(Framing::ContentLength), 2).await;
        assert_handshake_and_tools(&replies, Framing::ContentLength);
    }

    #[tokio::test]
    async fn a_session_answers_the_requests_after_a_frame_whose_length_overran_them() {
        // Into the next frame's header line by fewer bytes than its name
        // has, and well past it.
        for overrun in (1..CONTENT_LENGTH.len()).chain([30]) {
            let input = [
                framed(INITIALIZE),
                framed(INITIALIZED),
                framed_as(&ping(3), ping(3).len() + overrun),
                framed(TOOLS_LIST),
            ]
            .concat();
            let replies = serve(&input, 3).await;
            assert!(
                replies
                    .iter()
                    .all(|(seen, _)| *seen == Framing::ContentLength),
                "overrun {overrun}: {replies:?}"
            );
            assert_eq!(replies[0].1["id"], json!(1), "overrun {overrun}");
            assert_eq!(replies[1].1["id"], Value::Null, "overrun {overrun}");
            assert_eq!(replies[1].1["error"]["code"], json!(PARSE_ERROR));
            assert_eq!(replies[2].1["id"], json!(2), "overrun {overrun}");
            assert!(
                replies[2].1["result"]["tools"].is_array(),
                "overrun {overrun}: {replies:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_session_ends_after_the_parse_error_for_a_header_block_that_cannot_be_used() {
        let input = [
            framed(INITIALIZE),
            framed(INITIALIZED),
            b"Content-Length: abc\r\n\r\n".to_vec(),
            framed(TOOLS_LIST),
        ]
        .concat();
        let (mut client, server_end) = tokio::io::duplex(1 << 20);
        let (read, write) = tokio::io::split(server_end);
        client.write_all(&input).await.unwrap();
        let running = server()
            .serve(StdioTransport::new(read, write))
            .await
            .unwrap();
        // The server ends the session on its own, with the error written
        // before it does.
        running.waiting().await.unwrap();
        let mut out = Vec::new();
        client.read_to_end(&mut out).await.unwrap();
        let replies = messages_in(&out);
        assert_eq!(replies.len(), 2, "{replies:?}");
        assert_eq!(replies[0].1["id"], json!(1));
        assert_eq!(replies[1].0, Framing::ContentLength);
        assert_eq!(replies[1].1["error"]["code"], json!(PARSE_ERROR));
        assert_eq!(
            replies[1].1["error"]["data"],
            json!("Content-Length is not a byte count")
        );
    }
}
