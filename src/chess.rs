//! Chess: the rules, the state, the notation and every word the page shows.
//!
//! No `web-sys`, no `js-sys`, no `wasm-bindgen`, so this module compiles and
//! runs natively under `cargo test`. Keep it that way: the moment it reaches
//! for `document`, its tests stop running and everything a person can reason
//! about moves into `crate::ui`, where it can only be checked in a browser.
//!
//! Rules coverage: piece moves and captures, check, checkmate and stalemate,
//! castling with every precondition, en passant, promotion (all four pieces;
//! the page offers the queen), and move legality — a move may not leave the
//! mover's own king in check, which subsumes pins and every other way a move
//! can be illegal by self-check. Time control: each side has an initial time
//! and may receive a Fischer increment after every move; the clocks start
//! with the first move, the side to move burns down, and a side that runs out
//! of time loses on time. Not enforced, and honest about it: the fifty-move
//! rule and threefold repetition. The half-move clock is still tracked, so
//! enforcing the fifty-move rule later needs no migration.

/// The `localStorage` key this app writes under.
///
/// One key per app, so two PWAs served from the same origin cannot read or
/// overwrite each other's state.
pub const STORAGE_KEY: &str = "chess.game";

/// The starting position, in FEN. Written down for the parser's tests and for
/// documentation; [`Position::initial`] builds the real start position
/// programmatically, so the app cannot fail to start over a parse.
pub const START_FEN: &str = "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1";

/// The first token of a stored game. A stored string that does not open with
/// it is not ours, and becomes a fresh game.
const STORE_VERSION: &str = "v1";

/// The first token of a stored timed game: `v2 <initial>+<increment>
/// <white_ms> <black_ms>`, then `uci@before_ms` per ply and an optional
/// `rw`/`rb`/`tw`/`tb` ending. See [`Game::to_stored`] and [`Game::from_stored`].
const TIMED_VERSION: &str = "v2";

/// A time in milliseconds. The clock's unit throughout: readings are compared
/// and subtracted in it, and only [`format_time`] turns one into digits.
pub type Millis = i64;

/// A time control: what each side starts with, and the Fischer increment
/// added to the mover's clock after each move.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeControl {
    /// Each side's time at the start, in milliseconds.
    pub initial: Millis,
    /// Added to the mover's clock after each move, in milliseconds.
    pub increment: Millis,
}

impl TimeControl {
    /// Fields a stored timed game's header carries, and a link message's
    /// control token: `initial+increment` in milliseconds.
    #[must_use]
    pub fn to_token(self) -> String {
        format!("{}+{}", self.initial, self.increment)
    }

    /// The control a `initial+increment` token names, within the same bounds
    /// a stored control must sit inside.
    #[must_use]
    pub fn from_token(token: &str) -> Option<Self> {
        let (initial, increment) = parse_control(token)?;
        Some(Self { initial, increment })
    }
}

/// One choice in the time-control selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimePreset {
    /// The selector's visible text: `Unlimited`, or minutes plus increment
    /// seconds like `3+2`.
    pub label: &'static str,
    /// `None` is an untimed game: the clocks show a dash and never run.
    pub control: Option<TimeControl>,
}

/// The time controls the selector offers, in order. Minutes, then the
/// increment in seconds: `3+2` is three minutes each with two seconds added
/// after every move.
pub const TIME_PRESETS: [TimePreset; 9] = [
    TimePreset {
        label: "Unlimited",
        control: None,
    },
    TimePreset {
        label: "1+0",
        control: Some(TimeControl {
            initial: 60_000,
            increment: 0,
        }),
    },
    TimePreset {
        label: "3+0",
        control: Some(TimeControl {
            initial: 180_000,
            increment: 0,
        }),
    },
    TimePreset {
        label: "3+2",
        control: Some(TimeControl {
            initial: 180_000,
            increment: 2_000,
        }),
    },
    TimePreset {
        label: "5+0",
        control: Some(TimeControl {
            initial: 300_000,
            increment: 0,
        }),
    },
    TimePreset {
        label: "5+3",
        control: Some(TimeControl {
            initial: 300_000,
            increment: 3_000,
        }),
    },
    TimePreset {
        label: "10+0",
        control: Some(TimeControl {
            initial: 600_000,
            increment: 0,
        }),
    },
    TimePreset {
        label: "10+5",
        control: Some(TimeControl {
            initial: 600_000,
            increment: 5_000,
        }),
    },
    TimePreset {
        label: "15+10",
        control: Some(TimeControl {
            initial: 900_000,
            increment: 10_000,
        }),
    },
];

/// The time control a fresh visit starts with: ten minutes a side, no
/// increment.
pub const DEFAULT_TIME_CONTROL: Option<TimeControl> = Some(TimeControl {
    initial: 600_000,
    increment: 0,
});

/// The bounds a stored time control must sit inside, so a hand-edited entry
/// cannot ask for a clock no phone can show or an increment larger than any
/// game has use for. The initial time may be up to a day; the increment up to
/// an hour.
const MAX_INITIAL: Millis = 24 * 60 * 60 * 1000;
const MAX_INCREMENT: Millis = 60 * 60 * 1000;

/// The most a stored clock reading may hold: a day plus the largest increment
/// a hundred-move game could legitimately have added. Anything above is
/// corrupt, not a long game.
const MAX_STORED_CLOCK: Millis = MAX_INITIAL + 200 * MAX_INCREMENT;

/// A remaining time as the clocks show it.
///
/// `h:mm:ss` from an hour up, `m:ss` from a minute up, and `ss.d` under a
/// minute: the tenth truncated, never rounded, so a running clock never
/// shows a time the player has not reached yet, and `00.0` is exactly zero.
#[must_use]
pub fn format_time(ms: Millis) -> String {
    let ms = ms.max(0);
    let tenths = ms / 100;
    let seconds = tenths / 10;
    let decimal = tenths % 10;
    let minutes = seconds / 60;
    let secs = seconds % 60;
    if minutes >= 60 {
        format!("{}:{:02}:{:02}", minutes / 60, minutes % 60, secs)
    } else if minutes > 0 {
        format!("{minutes}:{secs:02}")
    } else {
        format!("{secs:02}.{decimal}")
    }
}

/// White or Black.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Colour {
    White,
    Black,
}

impl Colour {
    /// The other side.
    #[must_use]
    pub const fn flip(self) -> Self {
        match self {
            Self::White => Self::Black,
            Self::Black => Self::White,
        }
    }

    /// The name in full, for words on the page.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::White => "White",
            Self::Black => "Black",
        }
    }

    /// The index into the pair of clocks and the stored header: white first.
    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::White => 0,
            Self::Black => 1,
        }
    }

    /// The direction pawns of this colour walk, in board indices per rank.
    ///
    /// Board index 0 is a8 and index 63 is h1, so white pawns walk towards
    /// *smaller* indices and black pawns towards larger ones.
    const fn pawn_step(self) -> i8 {
        match self {
            Self::White => -1,
            Self::Black => 1,
        }
    }

    /// The rank a pawn of this colour starts on.
    const fn pawn_home_rank(self) -> i8 {
        match self {
            Self::White => 6, // rank 2
            Self::Black => 1, // rank 7
        }
    }

    /// The rank this colour's pawns promote on.
    const fn promotion_rank(self) -> i8 {
        match self {
            Self::White => 0, // rank 8
            Self::Black => 7, // rank 1
        }
    }

    /// The square this colour's king starts on.
    const fn king_home(self) -> u8 {
        match self {
            Self::White => 60, // e1
            Self::Black => 4,  // e8
        }
    }
}

/// What a piece is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Pawn,
    Knight,
    Bishop,
    Rook,
    Queen,
    King,
}

impl Kind {
    /// The letter SAN and FEN use for this kind. Pawns have no letter in SAN;
    /// the `P` here is FEN's.
    #[must_use]
    pub const fn letter(self) -> char {
        match self {
            Self::Pawn => 'P',
            Self::Knight => 'N',
            Self::Bishop => 'B',
            Self::Rook => 'R',
            Self::Queen => 'Q',
            Self::King => 'K',
        }
    }

    /// The glyph the board draws for this kind.
    ///
    /// One filled glyph set for both colours: the shape comes from the font,
    /// the colour from the stylesheet, which is how a board keeps both sides
    /// readable on any square without a second font.
    #[must_use]
    pub const fn glyph(self) -> &'static str {
        match self {
            Self::Pawn => "\u{265F}",
            Self::Knight => "\u{265E}",
            Self::Bishop => "\u{265D}",
            Self::Rook => "\u{265C}",
            Self::Queen => "\u{265B}",
            Self::King => "\u{265A}",
        }
    }

    /// The kind a FEN letter stands for, upper or lower case.
    #[must_use]
    pub fn from_fen_char(letter: char) -> Option<Self> {
        Some(match letter {
            'P' | 'p' => Self::Pawn,
            'N' | 'n' => Self::Knight,
            'B' | 'b' => Self::Bishop,
            'R' | 'r' => Self::Rook,
            'Q' | 'q' => Self::Queen,
            'K' | 'k' => Self::King,
            _ => return None,
        })
    }
}

/// A piece: what it is and whose it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Piece {
    pub colour: Colour,
    pub kind: Kind,
}

impl Piece {
    #[must_use]
    pub const fn new(colour: Colour, kind: Kind) -> Self {
        Self { colour, kind }
    }

    /// The letter FEN writes for this piece.
    #[must_use]
    pub const fn fen_char(self) -> char {
        let letter = self.kind.letter();
        match self.colour {
            Colour::White => letter,
            Colour::Black => letter.to_ascii_lowercase(),
        }
    }
}

/// Which castling rights are still held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Castling {
    pub white_king: bool,
    pub white_queen: bool,
    pub black_king: bool,
    pub black_queen: bool,
}

impl Castling {
    /// Both sides may castle both ways.
    #[must_use]
    pub const fn all() -> Self {
        Self {
            white_king: true,
            white_queen: true,
            black_king: true,
            black_queen: true,
        }
    }

    #[must_use]
    pub const fn none() -> Self {
        Self {
            white_king: false,
            white_queen: false,
            black_king: false,
            black_queen: false,
        }
    }

    /// The FEN fragment: `KQkq`, or `-` when nothing is left.
    #[must_use]
    pub fn to_fen(self) -> String {
        let mut out = String::new();
        if self.white_king {
            out.push('K');
        }
        if self.white_queen {
            out.push('Q');
        }
        if self.black_king {
            out.push('k');
        }
        if self.black_queen {
            out.push('q');
        }
        if out.is_empty() {
            out.push('-');
        }
        out
    }
}

/// The board state proper: where the pieces stand, whose turn it is, and the
/// clocks a FEN carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Position {
    squares: [Option<Piece>; 64],
    pub turn: Colour,
    pub castling: Castling,
    /// The square a pawn could capture en passant, if one double-pushed on
    /// the move just played. It exists for that one move only.
    pub ep: Option<u8>,
    pub halfmove: u32,
    pub fullmove: u32,
}

/// A move: from square, to square, and the promotion kind when a pawn lands
/// on its last rank. Castling is a king move two files sideways; everything
/// else about it is implied by the position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Move {
    pub from: u8,
    pub to: u8,
    pub promotion: Option<Kind>,
}

/// What `make_move_unchecked` must be handed back to undo one ply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Undo {
    mv: Move,
    moved: Piece,
    /// The capture: the square the captured piece stood on (which is the
    /// destination, except for en passant) and the piece itself.
    captured: Option<(u8, Piece)>,
    castling: Castling,
    ep: Option<u8>,
    halfmove: u32,
    fullmove: u32,
}

/// One played ply: what it takes to undo the move, the pair of clocks as they
/// stood before it, and the mover's reading right after the move (increment
/// included), so [`Game::undo`] gives the time back and [`Game::to_stored`]
/// can record it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ply {
    undo: Undo,
    clock_before: [Millis; 2],
    after: Millis,
}

impl Ply {
    /// The colour that made the move.
    fn mover(&self) -> Colour {
        self.undo.moved.colour
    }
}

/// A move the rules refuse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Illegal;

/// The file of a board index, 0 = a-file.
const fn file_of(square: u8) -> u8 {
    square % 8
}

/// The rank of a board index, 0 = rank 8 (a8's rank, the top of the board).
const fn rank_of(square: u8) -> u8 {
    square / 8
}

/// The board index of a file and rank, both 0-based.
const fn at(file: i8, rank: i8) -> u8 {
    (rank * 8 + file) as u8
}

/// A board index as a signed offset arithmetic can work on.
///
/// `i8::from` has no `u8` form — the conversion is deliberate, every board
/// index is far inside `i8`'s range, and doing it in one named place keeps
/// the `as` casts from spreading through the movement code.
const fn wide(square: u8) -> i8 {
    square as i8
}

/// The board index one step away, or nothing when the step leaves the board.
fn step(square: u8, df: i8, dr: i8) -> Option<u8> {
    let file = wide(file_of(square)) + df;
    let rank = wide(rank_of(square)) + dr;
    if (0..8).contains(&file) && (0..8).contains(&rank) {
        Some(at(file, rank))
    } else {
        None
    }
}

/// `a1`..`h8`, for words on the page and for the move list.
#[must_use]
pub fn square_name(square: u8) -> String {
    let mut out = String::with_capacity(2);
    out.push((b'a' + file_of(square)) as char);
    out.push((b'8' - rank_of(square)) as char);
    out
}

/// The board index for a name like `e4`.
#[must_use]
pub fn parse_square(name: &str) -> Option<u8> {
    let bytes = name.as_bytes();
    if bytes.len() != 2 {
        return None;
    }
    let file = wide(bytes[0].checked_sub(b'a')?);
    let rank = 7 - wide(bytes[1].checked_sub(b'1')?);
    if (0..8).contains(&file) && (0..8).contains(&rank) {
        Some(at(file, rank))
    } else {
        None
    }
}

/// A knight's eight jumps.
const KNIGHT_STEPS: [(i8, i8); 8] = [
    (1, 2),
    (2, 1),
    (2, -1),
    (1, -2),
    (-1, -2),
    (-2, -1),
    (-2, 1),
    (-1, 2),
];

/// A king's eight one-steps, which are also every slider direction.
const ALL_STEPS: [(i8, i8); 8] = [
    (0, 1),
    (1, 1),
    (1, 0),
    (1, -1),
    (0, -1),
    (-1, -1),
    (-1, 0),
    (-1, 1),
];

const ORTHOGONAL: [(i8, i8); 4] = [(0, 1), (1, 0), (0, -1), (-1, 0)];
const DIAGONAL: [(i8, i8); 4] = [(1, 1), (1, -1), (-1, -1), (-1, 1)];

impl Position {
    /// The starting position, built piece by piece rather than parsed, so the
    /// app cannot fail to start over a string.
    #[must_use]
    pub fn initial() -> Self {
        let mut squares = [None; 64];
        let back = [
            Kind::Rook,
            Kind::Knight,
            Kind::Bishop,
            Kind::Queen,
            Kind::King,
            Kind::Bishop,
            Kind::Knight,
            Kind::Rook,
        ];
        for (file, &kind) in back.iter().enumerate() {
            let file = file as i8;
            squares[at(file, 0) as usize] = Some(Piece::new(Colour::Black, kind));
            squares[at(file, 1) as usize] = Some(Piece::new(Colour::Black, Kind::Pawn));
            squares[at(file, 6) as usize] = Some(Piece::new(Colour::White, Kind::Pawn));
            squares[at(file, 7) as usize] = Some(Piece::new(Colour::White, kind));
        }
        Self {
            squares,
            turn: Colour::White,
            castling: Castling::all(),
            ep: None,
            halfmove: 0,
            fullmove: 1,
        }
    }

    /// The piece on a square, if any.
    #[must_use]
    pub fn piece_at(&self, square: u8) -> Option<Piece> {
        self.squares[square as usize]
    }

    /// A FEN position, or `None` for anything unreadable.
    ///
    /// Needed to set up the specific positions the tests reason about;
    /// nothing on the app's own path depends on it, so a string this refuses
    /// cannot break a game — it just never becomes a position. It does not
    /// check that each side has exactly one king; it is a placement parser,
    /// not a legality judge.
    #[must_use]
    pub fn from_fen(fen: &str) -> Option<Self> {
        let mut fields = fen.split_whitespace();
        let placement = fields.next()?;
        let turn = match fields.next()? {
            "w" => Colour::White,
            "b" => Colour::Black,
            _ => return None,
        };
        let mut squares = [None; 64];
        let mut square = 0usize;
        for ch in placement.chars() {
            if ch == '/' {
                // Rows are written from rank 8 down; a slash is only legal at
                // a rank boundary.
                if !square.is_multiple_of(8) {
                    return None;
                }
            } else if let Some(skip) = ch.to_digit(10) {
                // Empty-run counts are 1..=8 in FEN; `0` names no square.
                if skip == 0 {
                    return None;
                }
                square += skip as usize;
            } else {
                let kind = Kind::from_fen_char(ch)?;
                let colour = if ch.is_ascii_uppercase() {
                    Colour::White
                } else {
                    Colour::Black
                };
                if squares.get(square)?.is_some() {
                    return None;
                }
                squares[square] = Some(Piece::new(colour, kind));
                square += 1;
            }
            if square > 64 {
                return None;
            }
        }
        if square != 64 {
            return None;
        }

        let mut castling = Castling::none();
        let castling_field = fields.next()?;
        if castling_field != "-" {
            for ch in castling_field.chars() {
                match ch {
                    'K' => castling.white_king = true,
                    'Q' => castling.white_queen = true,
                    'k' => castling.black_king = true,
                    'q' => castling.black_queen = true,
                    _ => return None,
                }
            }
        }

        let ep = match fields.next()? {
            "-" => None,
            name => Some(parse_square(name)?),
        };
        let halfmove = fields.next()?.parse::<u32>().ok()?;
        let fullmove = fields.next()?.parse::<u32>().ok()?;
        if fields.next().is_some() {
            return None;
        }
        Some(Self {
            squares,
            turn,
            castling,
            ep,
            halfmove,
            fullmove,
        })
    }

    /// The FEN for this position.
    #[must_use]
    pub fn to_fen(&self) -> String {
        let mut placement = String::with_capacity(70);
        for rank in 0..8_i8 {
            let mut empty = 0;
            for file in 0..8_i8 {
                match self.squares[at(file, rank) as usize] {
                    None => empty += 1,
                    Some(piece) => {
                        if empty > 0 {
                            placement.push_str(&empty.to_string());
                            empty = 0;
                        }
                        placement.push(piece.fen_char());
                    }
                }
            }
            if empty > 0 {
                placement.push_str(&empty.to_string());
            }
            if rank != 7 {
                placement.push('/');
            }
        }
        let turn = match self.turn {
            Colour::White => "w",
            Colour::Black => "b",
        };
        let ep = self.ep.map_or_else(|| "-".to_owned(), square_name);
        format!(
            "{placement} {turn} {} {ep} {} {}",
            self.castling.to_fen(),
            self.halfmove,
            self.fullmove
        )
    }

    /// Every move the side to move may legally make.
    ///
    /// Pseudo-legal generation first, then one honest filter: a candidate is
    /// kept only if playing it leaves the mover's own king unattacked. That
    /// one rule covers pins, double checks and every other self-check.
    #[must_use]
    pub fn legal_moves(&self) -> Vec<Move> {
        let mut moves = self.pseudo_moves();
        moves.retain(|&mv| {
            let mut next = self.clone();
            next.make_move_unchecked(mv);
            let mover = self.turn;
            !next.is_attacked(next.king_square(mover), mover.flip())
        });
        moves
    }

    /// Whether `colour`'s king is attacked right now.
    #[must_use]
    pub fn in_check(&self, colour: Colour) -> bool {
        self.is_attacked(self.king_square(colour), colour.flip())
    }

    /// The square `colour`'s king stands on. Every position this module
    /// builds has one; a FEN without both kings is refused at the placement
    /// count... which is why `from_fen` documents itself as a placement
    /// parser, and callers hand it only whole-board strings.
    fn king_square(&self, colour: Colour) -> u8 {
        let king = Piece::new(colour, Kind::King);
        self.squares
            .iter()
            .position(|square| *square == Some(king))
            .expect("every position this module builds has both kings") as u8
    }

    /// Whether any piece of `by` attacks `target`.
    fn is_attacked(&self, target: u8, by: Colour) -> bool {
        let hits = |square: Option<u8>, kinds: &[Kind]| {
            square.is_some_and(|s| {
                self.squares[s as usize]
                    .is_some_and(|piece| piece.colour == by && kinds.contains(&piece.kind))
            })
        };

        // A pawn of `by` attacks one rank ahead of itself, so the attackers
        // of `target` sit one step behind it, on either diagonal.
        let dr = -by.pawn_step();
        for df in [-1_i8, 1] {
            if hits(step(target, df, dr), &[Kind::Pawn]) {
                return true;
            }
        }
        for &(df, dr) in &KNIGHT_STEPS {
            if hits(step(target, df, dr), &[Kind::Knight]) {
                return true;
            }
        }
        for &(df, dr) in &ALL_STEPS {
            if hits(step(target, df, dr), &[Kind::King]) {
                return true;
            }
        }
        // Sliding pieces: walk each ray to the first piece on it.
        for &(df, dr) in &ORTHOGONAL {
            let mut square = step(target, df, dr);
            while let Some(s) = square {
                match self.squares[s as usize] {
                    Some(piece) => {
                        if piece.colour == by && matches!(piece.kind, Kind::Rook | Kind::Queen) {
                            return true;
                        }
                        break;
                    }
                    None => square = step(s, df, dr),
                }
            }
        }
        for &(df, dr) in &DIAGONAL {
            let mut square = step(target, df, dr);
            while let Some(s) = square {
                match self.squares[s as usize] {
                    Some(piece) => {
                        if piece.colour == by && matches!(piece.kind, Kind::Bishop | Kind::Queen) {
                            return true;
                        }
                        break;
                    }
                    None => square = step(s, df, dr),
                }
            }
        }
        false
    }

    /// Every pseudo-legal move for the side to move: the piece shapes, the
    /// castling preconditions, en passant — everything except the self-check
    /// filter, which `legal_moves` applies.
    fn pseudo_moves(&self) -> Vec<Move> {
        let mut moves = Vec::with_capacity(40);
        let turn = self.turn;
        for square in 0..64_u8 {
            let Some(piece) = self.squares[square as usize] else {
                continue;
            };
            if piece.colour != turn {
                continue;
            }
            match piece.kind {
                Kind::Pawn => self.pawn_moves(square, piece.colour, &mut moves),
                Kind::Knight => {
                    for &(df, dr) in &KNIGHT_STEPS {
                        self.push_step(square, df, dr, &mut moves);
                    }
                }
                Kind::Bishop => self.push_rays(square, &DIAGONAL, &mut moves),
                Kind::Rook => self.push_rays(square, &ORTHOGONAL, &mut moves),
                Kind::Queen => self.push_rays(square, &ALL_STEPS, &mut moves),
                Kind::King => {
                    for &(df, dr) in &ALL_STEPS {
                        self.push_step(square, df, dr, &mut moves);
                    }
                    self.castling_moves(square, &mut moves);
                }
            }
        }
        moves
    }

    /// Pawn moves from `square`: pushes, double pushes, captures, en passant
    /// and promotions. A promotion generates all four choices; the page picks
    /// the queen, the rules keep the rest.
    fn pawn_moves(&self, square: u8, colour: Colour, moves: &mut Vec<Move>) {
        let dir = colour.pawn_step();
        let last_rank = colour.promotion_rank();

        let push = |to: u8, moves: &mut Vec<Move>| {
            if wide(rank_of(to)) == last_rank {
                for kind in [Kind::Queen, Kind::Rook, Kind::Bishop, Kind::Knight] {
                    moves.push(Move {
                        from: square,
                        to,
                        promotion: Some(kind),
                    });
                }
            } else {
                moves.push(Move {
                    from: square,
                    to,
                    promotion: None,
                });
            }
        };

        // Forward: one square if empty, two from the home rank if both are.
        if let Some(one) = step(square, 0, dir) {
            if self.squares[one as usize].is_none() {
                push(one, moves);
                if wide(rank_of(square)) == colour.pawn_home_rank() {
                    if let Some(two) = step(square, 0, 2 * dir) {
                        if self.squares[two as usize].is_none() {
                            moves.push(Move {
                                from: square,
                                to: two,
                                promotion: None,
                            });
                        }
                    }
                }
            }
        }
        // Captures: a real enemy piece, or the en passant square.
        for df in [-1_i8, 1] {
            let Some(target) = step(square, df, dir) else {
                continue;
            };
            match self.squares[target as usize] {
                Some(captured) if captured.colour != colour => push(target, moves),
                Some(_) => {}
                None if self.ep == Some(target) => moves.push(Move {
                    from: square,
                    to: target,
                    promotion: None,
                }),
                None => {}
            }
        }
    }

    /// One-step moves to any empty or enemy square.
    fn push_step(&self, from: u8, df: i8, dr: i8, moves: &mut Vec<Move>) {
        let Some(to) = step(from, df, dr) else {
            return;
        };
        match self.squares[to as usize] {
            Some(occupant) if occupant.colour == self.turn => {}
            _ => moves.push(Move {
                from,
                to,
                promotion: None,
            }),
        }
    }

    /// Sliding moves along each direction until the board edge or a piece.
    fn push_rays(&self, from: u8, directions: &[(i8, i8)], moves: &mut Vec<Move>) {
        for &(df, dr) in directions {
            let mut square = step(from, df, dr);
            while let Some(to) = square {
                match self.squares[to as usize] {
                    Some(occupant) => {
                        if occupant.colour != self.turn {
                            moves.push(Move {
                                from,
                                to,
                                promotion: None,
                            });
                        }
                        break;
                    }
                    None => {
                        moves.push(Move {
                            from,
                            to,
                            promotion: None,
                        });
                        square = step(to, df, dr);
                    }
                }
            }
        }
    }

    /// Castling for the king standing on its home square.
    ///
    /// The preconditions, all checked here: the right is still held, the
    /// squares between king and rook are empty (the b-file included, for the
    /// queenside rook's path), the king is not in check, and the square it
    /// crosses is not attacked. The square it lands on is left to the same
    /// self-check filter every other move goes through.
    fn castling_moves(&self, king_square: u8, moves: &mut Vec<Move>) {
        let turn = self.turn;
        if king_square != turn.king_home() || self.in_check(turn) {
            return;
        }
        let (king_right, queen_right, home_rank) = match turn {
            Colour::White => (self.castling.white_king, self.castling.white_queen, 7_i8),
            Colour::Black => (self.castling.black_king, self.castling.black_queen, 0_i8),
        };
        let empty = |square: u8| self.squares[square as usize].is_none();
        let safe = |square: u8| !self.is_attacked(square, turn.flip());

        if king_right
            && empty(at(5, home_rank))
            && empty(at(6, home_rank))
            && safe(at(5, home_rank))
        {
            moves.push(Move {
                from: king_square,
                to: at(6, home_rank),
                promotion: None,
            });
        }
        if queen_right
            && empty(at(1, home_rank))
            && empty(at(2, home_rank))
            && empty(at(3, home_rank))
            && safe(at(3, home_rank))
        {
            moves.push(Move {
                from: king_square,
                to: at(2, home_rank),
                promotion: None,
            });
        }
    }

    /// Play a move known to be legal, and return what it takes to undo it.
    ///
    /// Internal: [`Position::legal_moves`] and [`Game::play`] are the honest
    /// doors; this one is the machinery they share.
    fn make_move_unchecked(&mut self, mv: Move) -> Undo {
        let moved = self.squares[mv.from as usize]
            .unwrap_or_else(|| panic!("make_move on an empty square {}", square_name(mv.from)));
        let undo = Undo {
            mv,
            moved,
            captured: self.captured_square(mv, moved).map(|square| {
                (
                    square,
                    self.squares[square as usize].expect("the capture names an occupied square"),
                )
            }),
            castling: self.castling,
            ep: self.ep,
            halfmove: self.halfmove,
            fullmove: self.fullmove,
        };

        let is_pawn = moved.kind == Kind::Pawn;

        self.squares[mv.from as usize] = None;
        if let Some((square, _)) = undo.captured {
            self.squares[square as usize] = None;
        }
        self.squares[mv.to as usize] = Some(match mv.promotion {
            Some(kind) => Piece::new(moved.colour, kind),
            None => moved,
        });

        // Castling also walks the rook out of the corner.
        match wide(file_of(mv.to)) - wide(file_of(mv.from)) {
            2 if moved.kind == Kind::King => {
                let rank = wide(rank_of(mv.from));
                self.squares[at(5, rank) as usize] = self.squares[at(7, rank) as usize].take();
            }
            -2 if moved.kind == Kind::King => {
                let rank = wide(rank_of(mv.from));
                self.squares[at(3, rank) as usize] = self.squares[at(0, rank) as usize].take();
            }
            _ => {}
        }

        // The clocks. A pawn move or a capture resets the half-move clock;
        // black's move closes a full move.
        self.halfmove = if is_pawn || undo.captured.is_some() {
            0
        } else {
            self.halfmove.saturating_add(1)
        };
        if self.turn == Colour::Black {
            self.fullmove = self.fullmove.saturating_add(1);
        }

        // The en passant target exists only for the one move that can use it:
        // the square a double-pushing pawn ran over.
        self.ep = if is_pawn
            && wide(rank_of(mv.to)) - wide(rank_of(mv.from)) == 2 * moved.colour.pawn_step()
        {
            Some(at(
                wide(file_of(mv.from)),
                wide(rank_of(mv.from)) + moved.colour.pawn_step(),
            ))
        } else {
            None
        };

        // Rights die with the king that moves, and with the rook that leaves
        // — or is captured on — its home corner. (a8, h8, a1, h1.)
        if moved.kind == Kind::King {
            match moved.colour {
                Colour::White => {
                    self.castling.white_king = false;
                    self.castling.white_queen = false;
                }
                Colour::Black => {
                    self.castling.black_king = false;
                    self.castling.black_queen = false;
                }
            }
        }
        if mv.from == 0 || mv.to == 0 {
            // a8: black's queenside rook.
            self.castling.black_queen = false;
        }
        if mv.from == 7 || mv.to == 7 {
            // h8: black's kingside rook.
            self.castling.black_king = false;
        }
        if mv.from == 56 || mv.to == 56 {
            // a1: white's queenside rook.
            self.castling.white_queen = false;
        }
        if mv.from == 63 || mv.to == 63 {
            // h1: white's kingside rook.
            self.castling.white_king = false;
        }

        self.turn = self.turn.flip();
        undo
    }

    /// The square a capture removes a piece from, for the move just played.
    fn captured_square(&self, mv: Move, moved: Piece) -> Option<u8> {
        if moved.kind != Kind::Pawn {
            return self.squares[mv.to as usize].map(|_| mv.to);
        }
        if file_of(mv.from) != file_of(mv.to) && Some(mv.to) == self.ep {
            // En passant: the captured pawn is beside the destination, on the
            // rank the capture started from.
            return Some(at(wide(file_of(mv.to)), wide(rank_of(mv.from))));
        }
        self.squares[mv.to as usize].map(|_| mv.to)
    }

    /// Undo one ply, restoring the position to what `make_move_unchecked`
    /// found. The two are exact inverses; the round trip is unit tested.
    fn unmake_move(&mut self, undo: Undo) {
        let mv = undo.mv;
        self.squares[mv.from as usize] = Some(undo.moved);
        self.squares[mv.to as usize] = None;
        if let Some((square, piece)) = undo.captured {
            self.squares[square as usize] = Some(piece);
        }
        match wide(file_of(mv.to)) - wide(file_of(mv.from)) {
            2 if undo.moved.kind == Kind::King => {
                let rank = wide(rank_of(mv.from));
                self.squares[at(7, rank) as usize] = self.squares[at(5, rank) as usize].take();
            }
            -2 if undo.moved.kind == Kind::King => {
                let rank = wide(rank_of(mv.from));
                self.squares[at(0, rank) as usize] = self.squares[at(3, rank) as usize].take();
            }
            _ => {}
        }
        self.castling = undo.castling;
        self.ep = undo.ep;
        self.halfmove = undo.halfmove;
        self.fullmove = undo.fullmove;
        self.turn = self.turn.flip();
    }
}

impl Move {
    /// The compact string a stored game keeps: `e2e4`, `e7e8q`.
    #[must_use]
    pub fn uci(&self) -> String {
        let mut out = square_name(self.from);
        out.push_str(&square_name(self.to));
        if let Some(kind) = self.promotion {
            out.push(kind.letter().to_ascii_lowercase());
        }
        out
    }
}

/// A whole game: the position, its history, how it ended if it has, and the
/// clocks when it is played under a time control.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Game {
    pos: Position,
    history: Vec<Ply>,
    /// The move list, in algebraic notation, one entry per ply.
    sans: Vec<String>,
    resigned: Option<Colour>,
    /// The time control in force, or `None` for an untimed game.
    control: Option<TimeControl>,
    /// Each side's remaining time in milliseconds, white first. Both zero
    /// when `control` is `None`.
    clock: [Millis; 2],
    /// The side whose clock ran out, if the game ended on time.
    time_forfeit: Option<Colour>,
}

/// How a game stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Ongoing,
    /// Won by mate, by resignation or on time, by this colour.
    Won(Colour),
    /// Stalemate. No draw-by-repetition or fifty-move outcome exists yet;
    /// see the module comment.
    Draw,
}

impl Default for Game {
    fn default() -> Self {
        Self::new()
    }
}

impl Game {
    /// A fresh, untimed game from the starting position.
    #[must_use]
    pub fn new() -> Self {
        Self::with_time_control(None)
    }

    /// A fresh game from the starting position under `control`, or untimed
    /// when it is `None`. Both clocks start full, and nothing runs until the
    /// first move: the clock is the first mover's to spend.
    #[must_use]
    pub fn with_time_control(control: Option<TimeControl>) -> Self {
        Self::from_position(Position::initial(), control)
    }

    /// The time control in force, or `None` for an untimed game.
    #[must_use]
    pub fn time_control(&self) -> Option<TimeControl> {
        self.control
    }

    /// Each side's remaining time in milliseconds, white first. Zeros for an
    /// untimed game.
    #[must_use]
    pub fn clock(&self) -> [Millis; 2] {
        self.clock
    }

    /// Whose clock is running right now, if any: in a timed game whose first
    /// move has been played and which is not over, that is the side to move.
    /// Untimed games, the starting position, and finished games have none.
    #[must_use]
    pub fn running(&self) -> Option<Colour> {
        if self.control.is_some() && !self.history.is_empty() && !self.is_over() {
            Some(self.pos.turn)
        } else {
            None
        }
    }

    /// The side that lost on time, if the game ended that way.
    #[must_use]
    pub fn time_forfeit(&self) -> Option<Colour> {
        self.time_forfeit
    }

    /// Recompute the running clock from the time elapsed since it was last
    /// anchored. `elapsed` is milliseconds since that anchor, and
    /// `anchor_remaining` is what [`Game::clock`] reported for the running
    /// side at it — the tick recomputes from the anchor rather than
    /// accumulating, so a delayed timer neither costs nor gains a player
    /// time. Returns the side that ran out of time, if this call is the one
    /// that ran it out.
    pub fn tick(&mut self, elapsed: Millis, anchor_remaining: Millis) -> Option<Colour> {
        let player = self.running()?;
        let elapsed = elapsed.max(0);
        if elapsed >= anchor_remaining {
            self.clock[player.index()] = 0;
            self.time_forfeit = Some(player);
            return Some(player);
        }
        self.clock[player.index()] = anchor_remaining - elapsed;
        None
    }

    /// The current position.
    #[must_use]
    pub fn position(&self) -> &Position {
        &self.pos
    }

    /// How the game stands: mate, stalemate, resignation, time, or still
    /// going.
    #[must_use]
    pub fn outcome(&self) -> Outcome {
        if let Some(colour) = self.resigned {
            return Outcome::Won(colour.flip());
        }
        if let Some(colour) = self.time_forfeit {
            return Outcome::Won(colour.flip());
        }
        if !self.pos.legal_moves().is_empty() {
            return Outcome::Ongoing;
        }
        if self.pos.in_check(self.pos.turn) {
            Outcome::Won(self.pos.turn.flip())
        } else {
            Outcome::Draw
        }
    }

    /// Whether the game is over and the board should stop taking moves.
    #[must_use]
    pub fn is_over(&self) -> bool {
        self.outcome() != Outcome::Ongoing
    }

    /// Whether the side to move is in check.
    #[must_use]
    pub fn in_check(&self) -> bool {
        self.pos.in_check(self.pos.turn)
    }

    /// Every move the side to move may legally make.
    #[must_use]
    pub fn legal_moves(&self) -> Vec<Move> {
        self.pos.legal_moves()
    }

    /// Play a move if it is legal, and record it in the move list.
    ///
    /// In a timed game the mover's increment is added to their clock as the
    /// move lands; the clock then passes to the other side.
    ///
    /// # Errors
    ///
    /// [`Illegal`] when the move is not one of the position's legal moves, or
    /// when the game is over; the state is untouched then.
    pub fn play(&mut self, mv: Move) -> Result<(), Illegal> {
        if self.is_over() {
            return Err(Illegal);
        }
        let legal = self.pos.legal_moves();
        if !legal.contains(&mv) {
            return Err(Illegal);
        }
        let clock_before = self.clock;
        let san = san(&self.pos, &legal, mv);
        let undo = self.pos.make_move_unchecked(mv);
        let mover = undo.moved.colour;
        if let Some(control) = self.control {
            self.clock[mover.index()] = self.clock[mover.index()].saturating_add(control.increment);
        }
        let after = self.clock[mover.index()];
        self.history.push(Ply {
            undo,
            clock_before,
            after,
        });
        self.sans.push(san);
        Ok(())
    }

    /// Play a move given as a stored-game string like `e2e4` or `e7e8q`.
    ///
    /// # Errors
    ///
    /// [`Illegal`] when no legal move has that name.
    pub fn play_uci(&mut self, text: &str) -> Result<(), Illegal> {
        let mv = self
            .pos
            .legal_moves()
            .into_iter()
            .find(|mv| mv.uci() == text)
            .ok_or(Illegal)?;
        self.play(mv)
    }

    /// The last move, for the highlight on the board.
    #[must_use]
    pub fn last_move(&self) -> Option<Move> {
        self.history.last().map(|ply| ply.undo.mv)
    }

    /// Whether anything can be undone. A game lost on time is final: the
    /// time is gone, so there is nothing to give back.
    #[must_use]
    pub fn can_undo(&self) -> bool {
        self.time_forfeit.is_none() && (!self.history.is_empty() || self.resigned.is_some())
    }

    /// The colour that made the last recorded move, if any move was played.
    #[must_use]
    pub fn last_mover(&self) -> Option<Colour> {
        self.history.last().map(Ply::mover)
    }

    /// Whether `colour` has a move of its own to take back.
    ///
    /// On one device the undo button belongs to whoever is to move and takes
    /// back the last ply whoever made it ([`Game::can_undo`]). Across a link
    /// each player may only take back their own move: a guest pressing undo
    /// must never reach across and retract the host's move.
    #[must_use]
    pub fn can_undo_as(&self, colour: Colour) -> bool {
        self.time_forfeit.is_none() && self.last_mover() == Some(colour)
    }

    /// Take back one ply — or, when the last thing that happened was a
    /// resignation, take the resignation back. The clocks go back to where
    /// they were before the ply.
    pub fn undo(&mut self) {
        if self.time_forfeit.is_some() {
            return;
        }
        if let Some(ply) = self.history.pop() {
            self.sans.pop();
            self.clock = ply.clock_before;
            self.pos.unmake_move(ply.undo);
        }
        self.resigned = None;
    }

    /// The side to move gives up.
    pub fn resign(&mut self) {
        if !self.is_over() {
            self.resigned = Some(self.pos.turn);
        }
    }

    /// A named side gives up, whoever is to move.
    ///
    /// The single-device `resign` is always the side to move, because that is
    /// the only side with a hand on the board. Over a link the two players
    /// are on different devices, so the player who presses Resign is named
    /// explicitly and may be the one waiting. A side that has already ended
    /// the game cannot resign it again.
    pub fn resign_as(&mut self, colour: Colour) {
        if !self.is_over() {
            self.resigned = Some(colour);
        }
    }

    /// A named side has run out of time.
    ///
    /// The ticking side reports its own flag over a link; the other device
    /// applies the same ending so both boards stop together. The only clock
    /// that can run out is the side to move's, so that is the only side this
    /// accepts — a late, duplicated or misdirected report must not end a game
    /// the stored form could not describe. The other device's reading of that
    /// clock may still show a few milliseconds left (the two run their own
    /// timers), so the report is taken on its word and the clock is set to
    /// zero here too.
    pub fn flag_as(&mut self, colour: Colour) -> bool {
        if self.is_over() || self.control.is_none() || self.pos.turn != colour {
            return false;
        }
        self.clock[colour.index()] = 0;
        self.time_forfeit = Some(colour);
        true
    }

    /// The move list, one string per full move: `1. e4 e5`.
    #[must_use]
    pub fn move_list(&self) -> Vec<String> {
        self.sans
            .chunks(2)
            .enumerate()
            .map(|(index, pair)| match pair {
                [white] => format!("{}. {white}", index + 1),
                [white, black] => format!("{}. {white} {black}", index + 1),
                _ => unreachable!("chunks(2) yields one or two"),
            })
            .collect()
    }

    /// The one place that turns the state into words on the page.
    #[must_use]
    pub fn status_line(&self) -> String {
        match self.outcome() {
            Outcome::Won(winner) => {
                if let Some(loser) = self.time_forfeit {
                    format!(
                        "{} ran out of time \u{b7} {} wins",
                        loser.name(),
                        winner.name()
                    )
                } else if self.resigned.is_some() {
                    format!(
                        "{} resigned \u{b7} {} wins",
                        winner.flip().name(),
                        winner.name()
                    )
                } else {
                    format!("Checkmate \u{b7} {} wins", winner.name())
                }
            }
            Outcome::Draw => "Stalemate \u{b7} draw".to_owned(),
            Outcome::Ongoing => {
                let check = if self.in_check() {
                    " \u{b7} in check"
                } else {
                    ""
                };
                format!("{} to move{check}", self.pos.turn.name())
            }
        }
    }

    /// What to persist, or `None` while the game has not started.
    ///
    /// `None` at the start keeps a visit that never played from writing
    /// anything at all. An untimed game keeps the original `v1` shape — the
    /// move tokens, plus any resignation — exactly as before time controls
    /// existed. A timed game is `v2`: the control, the two clocks as they
    /// stand now, each ply as `uci@before` (the mover's reading when the move
    /// was made, so the increment is added back on replay and undo restores
    /// the exact reading), and the ending if there is one.
    #[must_use]
    pub fn to_stored(&self) -> Option<String> {
        if self.history.is_empty() && self.resigned.is_none() && self.time_forfeit.is_none() {
            return None;
        }
        let Some(control) = self.control else {
            let mut tokens = vec![STORE_VERSION.to_owned()];
            tokens.extend(self.history.iter().map(|ply| ply.undo.mv.uci()));
            if let Some(colour) = self.resigned {
                tokens.push(ending_token(colour, 'r'));
            }
            return Some(tokens.join(" "));
        };
        let mut tokens = vec![
            TIMED_VERSION.to_owned(),
            format!("{}+{}", control.initial, control.increment),
            self.clock[0].to_string(),
            self.clock[1].to_string(),
        ];
        for ply in &self.history {
            tokens.push(format!(
                "{}@{}",
                ply.undo.mv.uci(),
                ply.clock_before[ply.mover().index()]
            ));
        }
        if let Some(colour) = self.resigned {
            tokens.push(ending_token(colour, 'r'));
        }
        if let Some(colour) = self.time_forfeit {
            tokens.push(ending_token(colour, 't'));
        }
        Some(tokens.join(" "))
    }

    /// A stored game read back, or a fresh game for anything unreadable.
    ///
    /// Every token is replayed against the rules, so a truncated, edited or
    /// corrupt entry can only become a fresh game — never a position that
    /// could not exist. A move token after an ending is corrupt the same
    /// way: the replay stops there and starts over. Every game this app
    /// stores started from the initial position, so the replay starts there
    /// too.
    #[must_use]
    pub fn from_stored(raw: Option<&str>) -> Self {
        Self::replay_from(Position::initial(), raw)
    }

    /// The replay [`Game::from_stored`] runs, from an explicit start.
    ///
    /// Internal, and open to the tests so they can replay a game that began
    /// somewhere else; the app itself always passes the initial position.
    fn replay_from(start: Position, raw: Option<&str>) -> Self {
        let Some(text) = raw else {
            return Self::new();
        };
        let mut tokens = text.split_whitespace();
        match tokens.next() {
            Some(STORE_VERSION) => Self::replay_untimed(start, tokens).unwrap_or_else(Self::new),
            Some(TIMED_VERSION) => Self::replay_timed(start, tokens).unwrap_or_else(Self::new),
            _ => Self::new(),
        }
    }

    /// Replay a `v1` (untimed) stored game.
    fn replay_untimed<'a>(start: Position, tokens: impl Iterator<Item = &'a str>) -> Option<Self> {
        let mut game = Self::from_position(start, None);
        for token in tokens {
            match token {
                "rw" => game.resigned = Some(Colour::White),
                "rb" => game.resigned = Some(Colour::Black),
                _ => {
                    if game.resigned.is_some() || game.play_uci(token).is_err() {
                        return None;
                    }
                }
            }
        }
        Some(game)
    }

    /// Replay a `v2` (timed) stored game.
    ///
    /// The clocks are rebuilt from the plies first — each `before` can only
    /// be no more than the mover's clock already stood at — and then the
    /// header's current readings are laid over them, allowed only to be no
    /// more than that: a clock never gains time except by the increment,
    /// which is added here exactly as [`Game::play`] adds it. Anything off is
    /// `None`, which the caller turns into a fresh game.
    fn replay_timed<'a>(
        start: Position,
        mut tokens: impl Iterator<Item = &'a str>,
    ) -> Option<Self> {
        let (initial, increment) = parse_control(tokens.next()?)?;
        let mut game = Self::from_position(start, Some(TimeControl { initial, increment }));
        let white_now = parse_clock(tokens.next()?)?;
        let black_now = parse_clock(tokens.next()?)?;
        let mut ended = false;
        for token in tokens {
            if ended {
                return None;
            }
            if let Some((tag, side)) = parse_ending(token) {
                match tag {
                    // A resignation may come from either side: on one device
                    // the side to move gives up, and across a link the player
                    // waiting may resign on their own device. Both are
                    // recorded the same way and the outcome is the same
                    // win for the other colour.
                    'r' => game.resigned = Some(side),
                    // A flag is only ever the side to move running out: that
                    // is the only clock that runs.
                    _ => {
                        if side != game.pos.turn {
                            return None;
                        }
                        game.time_forfeit = Some(side);
                    }
                }
                ended = true;
                continue;
            }
            let (uci, before) = token.split_once('@')?;
            let before = parse_clock(before)?;
            let mover = game.pos.turn;
            if before > game.clock[mover.index()] {
                return None;
            }
            game.clock[mover.index()] = before;
            game.play_uci(uci).ok()?;
        }
        // The header's readings are the clocks as they stand now: each is no
        // more than the replayed clock, and a side that ran out on time reads
        // exactly zero.
        if white_now > game.clock[0] || black_now > game.clock[1] {
            return None;
        }
        game.clock = [white_now, black_now];
        if let Some(loser) = game.time_forfeit {
            if game.clock[loser.index()] != 0 {
                return None;
            }
        }
        Some(game)
    }

    /// A game over an explicit position, with no history and fresh clocks.
    fn from_position(pos: Position, control: Option<TimeControl>) -> Self {
        let clock = control.map_or([0, 0], |c| [c.initial, c.initial]);
        Self {
            pos,
            history: Vec::new(),
            sans: Vec::new(),
            resigned: None,
            control,
            clock,
            time_forfeit: None,
        }
    }
}

/// A stored ending token: `r` for a resignation or `t` for a time forfeit,
/// suffixed with the colour: `rw`, `rb`, `tw`, `tb`.
fn ending_token(colour: Colour, tag: char) -> String {
    let side = match colour {
        Colour::White => 'w',
        Colour::Black => 'b',
    };
    format!("{tag}{side}")
}

/// The tag and colour of a stored ending token, if the token is one.
fn parse_ending(token: &str) -> Option<(char, Colour)> {
    let mut chars = token.chars();
    let tag = chars.next()?;
    let side = chars.next()?;
    if chars.next().is_some() || !matches!(tag, 'r' | 't') {
        return None;
    }
    let colour = match side {
        'w' => Colour::White,
        'b' => Colour::Black,
        _ => return None,
    };
    Some((tag, colour))
}

/// Parse a stored `initial+increment` time control, within the bounds.
fn parse_control(token: &str) -> Option<(Millis, Millis)> {
    let (initial, increment) = token.split_once('+')?;
    let initial = initial.parse::<Millis>().ok()?;
    let increment = increment.parse::<Millis>().ok()?;
    if !(1..=MAX_INITIAL).contains(&initial) || !(0..=MAX_INCREMENT).contains(&increment) {
        return None;
    }
    Some((initial, increment))
}

/// Parse one stored clock reading, within the bounds.
fn parse_clock(token: &str) -> Option<Millis> {
    let value = token.parse::<Millis>().ok()?;
    (0..=MAX_STORED_CLOCK).contains(&value).then_some(value)
}

/// The algebraic notation for `mv` in `pos`, with `legal` the moves `pos`
/// offers — the list [`Game::play`] already holds, passed rather than
/// recomputed.
///
/// Owns every symbol the move list shows: the piece letters, the `x` of a
/// capture, disambiguation, `O-O`, `=Q`, and the `+`/`#` suffix.
#[must_use]
pub fn san(pos: &Position, legal: &[Move], mv: Move) -> String {
    let Some(moved) = pos.piece_at(mv.from) else {
        return String::new();
    };

    // Castling is spelled from the king's sideways walk, not from the rook.
    let file_gap = wide(file_of(mv.to)) - wide(file_of(mv.from));
    if moved.kind == Kind::King && file_gap.abs() == 2 {
        let base = if file_gap == 2 { "O-O" } else { "O-O-O" };
        return with_check_suffix(pos, mv, base);
    }

    let capture =
        pos.piece_at(mv.to).is_some() || (moved.kind == Kind::Pawn && Some(mv.to) == pos.ep);

    let mut out = String::with_capacity(8);
    if moved.kind == Kind::Pawn {
        if capture {
            // A pawn capture is named by the file it leaves.
            out.push((b'a' + file_of(mv.from)) as char);
            out.push('x');
        }
        out.push_str(&square_name(mv.to));
        if let Some(kind) = mv.promotion {
            out.push('=');
            out.push(kind.letter());
        }
    } else {
        out.push(moved.kind.letter());
        out.push_str(&disambiguation(pos, legal, mv));
        if capture {
            out.push('x');
        }
        out.push_str(&square_name(mv.to));
    }
    with_check_suffix(pos, mv, &out)
}

/// The file letter, rank digit or both that pick this move out from the other
/// identical pieces that could reach the same square.
fn disambiguation(pos: &Position, legal: &[Move], mv: Move) -> String {
    let Some(moved) = pos.piece_at(mv.from) else {
        return String::new();
    };
    let rivals: Vec<&Move> = legal
        .iter()
        .filter(|other| {
            other.to == mv.to && other.from != mv.from && pos.piece_at(other.from) == Some(moved)
        })
        .collect();
    if rivals.is_empty() {
        return String::new();
    }
    let file_clash = rivals
        .iter()
        .any(|other| file_of(other.from) == file_of(mv.from));
    let rank_clash = rivals
        .iter()
        .any(|other| rank_of(other.from) == rank_of(mv.from));
    let mut out = String::with_capacity(2);
    if !file_clash {
        out.push((b'a' + file_of(mv.from)) as char);
    } else if !rank_clash {
        out.push((b'8' - rank_of(mv.from)) as char);
    } else {
        out.push((b'a' + file_of(mv.from)) as char);
        out.push((b'8' - rank_of(mv.from)) as char);
    }
    out
}

/// `+` when the move gives check, `#` when it is mate. Plays the move on a
/// copy, because the suffix is a fact about the position it creates.
fn with_check_suffix(pos: &Position, mv: Move, base: &str) -> String {
    let mut next = pos.clone();
    next.make_move_unchecked(mv);
    if next.in_check(next.turn) {
        let suffix = if next.legal_moves().is_empty() {
            "#"
        } else {
            "+"
        };
        format!("{base}{suffix}")
    } else {
        base.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A position from FEN, unwrapped: the tests are about positions, not
    /// about the parser.
    fn fen(text: &str) -> Position {
        Position::from_fen(text).expect("the test FEN is well-formed")
    }

    /// A game standing at `text`, nothing played yet.
    fn game_at(text: &str) -> Game {
        Game::from_position(fen(text), None)
    }

    /// A fresh game with `moves` played from the start.
    fn played(moves: &[&str]) -> Game {
        let mut game = Game::new();
        for move_text in moves {
            game.play_uci(move_text).expect("the test move is legal");
        }
        game
    }

    /// The square a name names, unwrapped.
    fn sq(name: &str) -> u8 {
        parse_square(name).expect("the test square is well-formed")
    }

    /// The destinations the piece on `name` may legally go to.
    fn targets(game: &Game, name: &str) -> Vec<u8> {
        let from = sq(name);
        game.legal_moves()
            .into_iter()
            .filter(|mv| mv.from == from)
            .map(|mv| mv.to)
            .collect()
    }

    fn has_move(game: &Game, from: &str, to: &str) -> bool {
        let (from, to) = (sq(from), sq(to));
        game.legal_moves()
            .iter()
            .any(|mv| mv.from == from && mv.to == to)
    }

    /// Play the (queen-choosing) move `from`->`to`, or fail the test loudly.
    fn play_named(game: &mut Game, from: &str, to: &str) {
        let (from, to) = (sq(from), sq(to));
        let mv = game
            .legal_moves()
            .into_iter()
            .find(|mv| mv.from == from && mv.to == to)
            .unwrap_or_else(|| panic!("no legal move {from} -> {to}"));
        game.play(mv).expect("the move is legal");
    }

    #[test]
    fn a_fresh_game_is_the_starting_position() {
        let game = Game::new();
        assert_eq!(game.position().to_fen(), START_FEN);
        assert_eq!(game.status_line(), "White to move");
        assert_eq!(game.outcome(), Outcome::Ongoing);
        assert!(!game.is_over());
        assert_eq!(
            game.position().piece_at(sq("e2")),
            Some(Piece::new(Colour::White, Kind::Pawn))
        );
        assert_eq!(game.position().piece_at(sq("e4")), None);
    }

    #[test]
    fn the_initial_position_matches_its_fen() {
        // Built two ways, agreeing: the programmatic start and the parsed one.
        assert_eq!(Position::initial().to_fen(), START_FEN);
        assert_eq!(Position::from_fen(START_FEN), Some(Position::initial()));
    }

    #[test]
    fn pawns_step_one_and_open_with_two() {
        let game = Game::new();
        let mut e2 = targets(&game, "e2");
        e2.sort_unstable();
        let mut expected = [sq("e3"), sq("e4")];
        expected.sort_unstable();
        assert_eq!(e2, expected);
        // A pawn that has already moved has only the single step.
        let mut game = Game::new();
        play_named(&mut game, "e2", "e4");
        assert!(!has_move(&game, "e4", "e6"));
    }

    #[test]
    fn pawns_cannot_jump_or_capture_forward() {
        let game = game_at("4k3/8/8/4p3/4P3/8/8/4K3 w - - 0 1");
        // The square ahead is occupied, so no push; and a pawn never captures
        // straight ahead, so nothing at all.
        assert_eq!(targets(&game, "e4"), Vec::<u8>::new());
    }

    #[test]
    fn pawns_capture_diagonally_only_where_an_enemy_stands() {
        let game = game_at("4k3/8/8/8/3p4/4P3/8/4K3 w - - 0 1");
        let mut e3 = targets(&game, "e3");
        e3.sort_unstable();
        // The push to e4, the capture of the pawn on d4 — and no f4.
        assert_eq!(e3, [sq("d4"), sq("e4")]);
    }

    #[test]
    fn a_knight_in_the_corner_reaches_two_squares() {
        let game = game_at("4k3/8/8/8/8/8/8/N3K3 w - - 0 1");
        let mut a1 = targets(&game, "a1");
        a1.sort_unstable();
        assert_eq!(a1, [sq("b3"), sq("c2")]);
    }

    #[test]
    fn a_knight_in_the_centre_reaches_eight() {
        let game = game_at("4k3/8/8/3N4/8/8/8/4K3 w - - 0 1");
        assert_eq!(targets(&game, "d5").len(), 8);
    }

    #[test]
    fn sliders_stop_at_blocks_and_take_enemies() {
        let game = game_at("4k3/8/8/2r1n3/8/2R5/8/4K3 w - - 0 1");
        let c3 = targets(&game, "c3");
        // Up the c-file: c4, then the enemy rook on c5 as a capture, and no
        // c6 behind it. Along the rank: the empty squares either way.
        assert!(c3.contains(&sq("c4")));
        assert!(c3.contains(&sq("c5")));
        assert!(!c3.contains(&sq("c6")));
        assert!(c3.contains(&sq("b3")));
        assert!(c3.contains(&sq("a3")));
    }

    #[test]
    fn a_queen_combines_rook_and_bishop_lines() {
        let game = game_at("4k3/8/8/8/3Q4/8/8/4K3 w - - 0 1");
        let d4 = targets(&game, "d4");
        for name in ["d8", "a4", "h4", "g7", "a7", "b6"] {
            assert!(d4.contains(&sq(name)), "the queen reaches {name}");
        }
    }

    #[test]
    fn a_king_steps_one_square_in_every_direction() {
        let game = game_at("8/8/8/8/8/8/3K4/8 w - - 0 1");
        assert_eq!(targets(&game, "d2").len(), 8);
    }

    #[test]
    fn a_king_may_not_step_into_check() {
        let game = game_at("8/8/8/8/8/4r3/8/4K3 w - - 0 1");
        let king = targets(&game, "e1");
        // e2 is on the rook's file; d1, d2, f1 and f2 are not.
        assert!(!king.contains(&sq("e2")));
        for name in ["d1", "d2", "f1", "f2"] {
            assert!(king.contains(&sq(name)), "the king reaches {name}");
        }
    }

    #[test]
    fn a_pinned_knight_has_no_moves_at_all() {
        // The knight on e4 is pinned by the rook on e8; a knight can never
        // stay on the pin line, so it can never move.
        let game = game_at("4r3/8/8/8/4N3/8/8/4K3 w - - 0 1");
        assert_eq!(targets(&game, "e4"), Vec::<u8>::new());
        // The king can still step aside.
        assert!(!targets(&game, "e1").is_empty());
    }

    #[test]
    fn a_pin_still_allows_moving_along_the_line() {
        // The rook on e4 is pinned but may walk the e-file, including
        // capturing the pinner.
        let game = game_at("4r3/8/8/8/4R3/8/8/4K3 w - - 0 1");
        let e4 = targets(&game, "e4");
        for name in ["e3", "e5", "e6", "e8"] {
            assert!(e4.contains(&sq(name)), "the pinned rook slides to {name}");
        }
        assert!(!e4.contains(&sq("a4")));
    }

    #[test]
    fn check_must_be_answered() {
        // White is in check from the rook on e8: only king steps and the
        // bishop's block on e5 are legal anywhere.
        let game = game_at("4r3/8/8/8/8/2B5/8/4K3 w - - 0 1");
        assert!(game.in_check());
        for mv in game.legal_moves() {
            let addressed = mv.from == sq("e1") || mv.to == sq("e5");
            assert!(
                addressed,
                "a checked side may only save the king: {}",
                mv.uci()
            );
        }
    }

    #[test]
    fn a_double_check_is_answered_by_the_king_alone() {
        // Rook on e8 through the empty e-file, bishop on f2 on the diagonal:
        // no single piece move can address both.
        let game = game_at("4r3/8/8/8/8/8/5b2/4K3 w - - 0 1");
        assert!(game.in_check());
        let moves = game.legal_moves();
        assert!(!moves.is_empty(), "the king has somewhere to go");
        for mv in moves {
            assert_eq!(mv.from, sq("e1"), "double check: only the king moves");
        }
    }

    #[test]
    fn en_passant_exists_for_exactly_one_move() {
        // The white pawn has just double-pushed e2-e4, past the black pawn on
        // d4, which may take it en passant — this move only.
        let game = game_at("4k3/8/8/8/3pP3/8/8/4K3 b - e3 0 1");
        assert_eq!(game.position().ep, Some(sq("e3")));
        assert!(has_move(&game, "d4", "e3"));
        // One move each, and the chance is gone.
        let mut game = game;
        play_named(&mut game, "e8", "e7");
        play_named(&mut game, "e1", "e2");
        assert!(
            !has_move(&game, "d4", "e3"),
            "the en passant chance expired"
        );
    }

    #[test]
    fn en_passant_capture_removes_the_right_pawn() {
        let mut game = game_at("4k3/8/8/3pP3/8/8/8/4K3 w - d6 0 1");
        assert!(has_move(&game, "e5", "d6"));
        play_named(&mut game, "e5", "d6");
        assert_eq!(
            game.position().piece_at(sq("d5")),
            None,
            "the captured pawn is gone"
        );
        assert_eq!(
            game.position().piece_at(sq("d6")),
            Some(Piece::new(Colour::White, Kind::Pawn))
        );
    }

    #[test]
    fn en_passant_may_not_expose_own_king() {
        // Rank 5: black rook a5, black pawn d5, white pawn e5, white king h5.
        // Taking en passant empties the rank and the rook sees the king.
        let game = game_at("4k3/8/8/r2pP2K/8/8/8/8 w - d6 0 1");
        assert!(!game.in_check());
        assert!(
            !has_move(&game, "e5", "d6"),
            "en passant would expose the king along rank 5"
        );
        // The ordinary push, which leaves the d5 pawn blocking, is fine.
        assert!(has_move(&game, "e5", "e6"));
    }

    #[test]
    fn promotions_offer_all_four_pieces() {
        let game = game_at("8/4P3/7k/8/8/8/8/4K3 w - - 0 1");
        let promos: Vec<Option<Kind>> = game
            .legal_moves()
            .into_iter()
            .filter(|mv| mv.from == sq("e7"))
            .map(|mv| mv.promotion)
            .collect();
        assert_eq!(
            promos,
            vec![
                Some(Kind::Queen),
                Some(Kind::Rook),
                Some(Kind::Bishop),
                Some(Kind::Knight)
            ]
        );
    }

    #[test]
    fn a_promoted_pawn_becomes_what_it_chose() {
        let mut game = game_at("8/4P3/7k/8/8/8/8/4K3 w - - 0 1");
        game.play(Move {
            from: sq("e7"),
            to: sq("e8"),
            promotion: Some(Kind::Knight),
        })
        .expect("legal");
        assert_eq!(
            game.position().piece_at(sq("e8")),
            Some(Piece::new(Colour::White, Kind::Knight))
        );
    }

    #[test]
    fn black_promotes_on_the_first_rank() {
        let game = game_at("4k3/8/8/8/8/8/1p6/4K3 b - - 0 1");
        assert!(has_move(&game, "b2", "b1"));
    }

    #[test]
    fn castling_is_legal_when_every_precondition_holds() {
        let game = game_at("4k3/8/8/8/8/8/8/4K2R w K - 0 1");
        assert!(has_move(&game, "e1", "g1"));
    }

    #[test]
    fn castling_through_an_attacked_square_is_refused() {
        // The rook on f2 watches f1, the square the king crosses.
        let game = game_at("4k3/8/8/8/8/8/5r2/4K2R w K - 0 1");
        assert!(!has_move(&game, "e1", "g1"));
    }

    #[test]
    fn castling_while_in_check_is_refused() {
        let game = game_at("4k3/8/8/8/8/8/4r3/4K2R w K - 0 1");
        assert!(game.in_check());
        assert!(!has_move(&game, "e1", "g1"));
    }

    #[test]
    fn castling_with_a_piece_between_is_refused() {
        let game = game_at("4k3/8/8/8/8/8/8/4KB1R w K - 0 1");
        assert!(!has_move(&game, "e1", "g1"));
    }

    #[test]
    fn castling_into_an_attacked_landing_square_is_refused() {
        // The rook on g8 watches g1, the square the king lands on.
        let game = game_at("6r1/8/8/8/8/8/8/4K2R w K - 0 1");
        assert!(!has_move(&game, "e1", "g1"));
        // The king may still step to f1, which the rook does not watch.
        assert!(has_move(&game, "e1", "f1"));
    }

    #[test]
    fn castling_dies_when_the_king_moves() {
        let mut game = game_at("4k3/8/8/8/8/8/8/4K2R w K - 0 1");
        play_named(&mut game, "e1", "e2");
        play_named(&mut game, "e8", "e7");
        play_named(&mut game, "e2", "e1");
        play_named(&mut game, "e7", "e8");
        assert!(
            !has_move(&game, "e1", "g1"),
            "the right went with the king's first move"
        );
    }

    #[test]
    fn castling_dies_on_one_side_when_that_rook_moves() {
        let mut game = game_at("4k3/8/8/8/8/8/8/R3K2R w KQ - 0 1");
        play_named(&mut game, "a1", "a2");
        play_named(&mut game, "e8", "e7");
        play_named(&mut game, "a2", "a1");
        play_named(&mut game, "e7", "e8");
        assert!(!has_move(&game, "e1", "c1"), "the a-rook's right is gone");
        assert!(has_move(&game, "e1", "g1"), "the h-rook's right survives");
    }

    #[test]
    fn castling_dies_when_the_rook_is_captured() {
        // The bishop on g2 takes the h1 rook; the kingside right dies with
        // the capture, without the king or that rook ever having moved.
        let mut game = game_at("4k3/8/8/8/8/8/6b1/4K1NR w K - 0 1");
        play_named(&mut game, "g1", "f3"); // a move that touches no rights
        play_named(&mut game, "g2", "h1"); // black takes the rook
        assert_eq!(
            game.position().piece_at(sq("h1")),
            Some(Piece::new(Colour::Black, Kind::Bishop)),
            "the rook is really gone"
        );
        play_named(&mut game, "e1", "e2");
        play_named(&mut game, "e8", "e7");
        assert!(
            !has_move(&game, "e1", "g1"),
            "the right died at the capture; the king never moved"
        );
        assert!(has_move(&game, "e2", "e1"), "the game itself carries on");
    }

    #[test]
    fn queenside_castling_needs_the_b_file_empty() {
        let game = game_at("4k3/8/8/8/8/8/8/RN2K3 w Q - 0 1");
        assert!(!has_move(&game, "e1", "c1"));
    }

    #[test]
    fn castling_moves_both_pieces() {
        let mut game = game_at("4k3/8/8/8/8/8/8/4K2R w K - 0 1");
        play_named(&mut game, "e1", "g1");
        assert_eq!(
            game.position().piece_at(sq("g1")),
            Some(Piece::new(Colour::White, Kind::King))
        );
        assert_eq!(
            game.position().piece_at(sq("f1")),
            Some(Piece::new(Colour::White, Kind::Rook))
        );
        assert_eq!(game.position().piece_at(sq("h1")), None);
        assert_eq!(game.position().piece_at(sq("e1")), None);
    }

    #[test]
    fn fools_mate_is_mate() {
        let mut game = played(&["f2f3", "e7e5", "g2g4"]);
        play_named(&mut game, "d8", "h4");
        assert_eq!(game.outcome(), Outcome::Won(Colour::Black));
        assert!(game.is_over());
        assert_eq!(game.status_line(), "Checkmate \u{b7} Black wins");
    }

    #[test]
    fn a_back_rank_mate_ends_the_game() {
        // Rook on a8, king boxed in by its own pawns: the classic.
        let game = game_at("R5k1/5ppp/8/8/8/8/8/6K1 b - - 0 1");
        assert!(game.in_check());
        assert_eq!(game.outcome(), Outcome::Won(Colour::White));
        assert_eq!(game.status_line(), "Checkmate \u{b7} White wins");
    }

    #[test]
    fn stalemate_is_a_draw_with_no_moves_and_no_check() {
        let game = game_at("7k/5Q2/6K1/8/8/8/8/8 b - - 0 1");
        assert!(!game.in_check());
        assert_eq!(game.outcome(), Outcome::Draw);
        assert_eq!(game.status_line(), "Stalemate \u{b7} draw");
    }

    #[test]
    fn check_alone_is_not_the_end() {
        let game = game_at("4k3/8/8/8/8/8/4R3/4K3 b - - 0 1");
        assert!(game.in_check());
        assert_eq!(game.outcome(), Outcome::Ongoing);
        assert_eq!(game.status_line(), "Black to move \u{b7} in check");
    }

    #[test]
    fn resignation_wins_for_the_other_side_and_undo_revives() {
        // Two moves in: it is White's turn, and White gives up.
        let mut game = played(&["e2e4", "e7e5"]);
        game.resign();
        assert_eq!(game.outcome(), Outcome::Won(Colour::Black));
        assert_eq!(game.status_line(), "White resigned \u{b7} Black wins");
        game.undo();
        assert_eq!(game.outcome(), Outcome::Ongoing);
        assert_eq!(game.status_line(), "Black to move");
    }

    #[test]
    fn black_resigning_wins_for_white() {
        let mut game = played(&["e2e4", "e7e5", "a2a3"]);
        game.resign();
        assert_eq!(game.outcome(), Outcome::Won(Colour::White));
        assert_eq!(game.status_line(), "Black resigned \u{b7} White wins");
    }

    #[test]
    fn undo_restores_the_position_exactly() {
        let mut game = played(&["e2e4", "c7c5", "g1f3"]);
        let before = game.position().to_fen();
        let snapshot = game.clone();
        play_named(&mut game, "d7", "d6");
        game.undo();
        assert_eq!(game, snapshot);
        assert_eq!(game.position().to_fen(), before);
    }

    #[test]
    fn undo_across_castling_restores_both_pieces() {
        let mut game = game_at("4k3/8/8/8/8/8/8/4K2R w K - 0 1");
        let before = game.position().to_fen();
        play_named(&mut game, "e1", "g1");
        game.undo();
        assert_eq!(game.position().to_fen(), before);
    }

    #[test]
    fn undo_across_en_passant_restores_the_captured_pawn() {
        let mut game = game_at("4k3/8/8/3pP3/8/8/8/4K3 w - d6 0 1");
        let before = game.position().to_fen();
        play_named(&mut game, "e5", "d6");
        game.undo();
        assert_eq!(game.position().to_fen(), before);
    }

    #[test]
    fn the_clocks_track_pawn_moves_and_full_moves() {
        let mut game = played(&["g1f3"]);
        assert_eq!(game.position().halfmove, 1);
        assert_eq!(game.position().fullmove, 1);
        play_named(&mut game, "e7", "e5");
        assert_eq!(game.position().halfmove, 0, "a pawn move resets the clock");
        assert_eq!(
            game.position().fullmove,
            2,
            "black's move closes full move one"
        );
    }

    #[test]
    fn san_names_castling_both_ways() {
        let game = game_at("r3k2r/8/8/8/8/8/8/4K3 b kq - 0 1");
        let legal = game.legal_moves();
        let kingside = legal
            .iter()
            .find(|mv| mv.from == sq("e8") && mv.to == sq("g8"))
            .expect("O-O legal");
        let queenside = legal
            .iter()
            .find(|mv| mv.from == sq("e8") && mv.to == sq("c8"))
            .expect("O-O-O legal");
        assert_eq!(san(game.position(), &legal, *kingside), "O-O");
        assert_eq!(san(game.position(), &legal, *queenside), "O-O-O");
    }

    #[test]
    fn san_disambiguates_two_rooks_by_file() {
        // Rooks on a1 and f1 both reach d1: only the file tells them apart.
        let game = game_at("7k/8/8/8/8/8/8/R4RK1 w - - 0 1");
        let legal = game.legal_moves();
        let a1_to_d1 = legal
            .iter()
            .find(|mv| mv.from == sq("a1") && mv.to == sq("d1"))
            .expect("the a1 rook reaches d1");
        assert!(legal
            .iter()
            .any(|mv| mv.from == sq("f1") && mv.to == sq("d1")));
        assert_eq!(san(game.position(), &legal, *a1_to_d1), "Rad1");
    }

    #[test]
    fn san_disambiguates_two_rooks_by_rank_on_one_file() {
        // Rooks on a1 and a5 both reach a3: only the rank tells them apart.
        let game = game_at("7k/8/8/R7/8/8/8/R3K3 w - - 0 1");
        let legal = game.legal_moves();
        let a1_to_a3 = legal
            .iter()
            .find(|mv| mv.from == sq("a1") && mv.to == sq("a3"))
            .expect("the a1 rook reaches a3");
        assert!(legal
            .iter()
            .any(|mv| mv.from == sq("a5") && mv.to == sq("a3")));
        assert_eq!(san(game.position(), &legal, *a1_to_a3), "R1a3");
    }

    #[test]
    fn san_leaves_out_disambiguation_when_one_rook_is_blocked() {
        // With the king on e1, the h1 rook cannot reach d1 — so a1's move to
        // d1 is unambiguous, and no letter is needed.
        let game = game_at("4k3/8/8/8/8/8/8/R3K2R w - - 0 1");
        let legal = game.legal_moves();
        let a1_to_d1 = legal
            .iter()
            .find(|mv| mv.from == sq("a1") && mv.to == sq("d1"))
            .expect("the a1 rook reaches d1");
        assert!(!legal
            .iter()
            .any(|mv| mv.from == sq("h1") && mv.to == sq("d1")));
        assert_eq!(san(game.position(), &legal, *a1_to_d1), "Rd1");
    }

    #[test]
    fn san_names_a_king_move_without_rook_ambiguity() {
        let game = game_at("4k3/8/8/8/8/8/8/R3K2R w - - 0 1");
        let legal = game.legal_moves();
        let king = legal
            .iter()
            .find(|mv| mv.from == sq("e1") && mv.to == sq("f1"))
            .expect("Kf1 is legal");
        assert_eq!(san(game.position(), &legal, *king), "Kf1");
    }

    #[test]
    fn san_marks_captures_and_pawn_files() {
        let game = game_at("4k3/8/8/3p4/4P3/8/8/4K3 w - - 0 1");
        let legal = game.legal_moves();
        let capture = legal
            .iter()
            .find(|mv| mv.from == sq("e4") && mv.to == sq("d5"))
            .expect("exd5");
        assert_eq!(san(game.position(), &legal, *capture), "exd5");
    }

    #[test]
    fn san_marks_mate() {
        let game = played(&["f2f3", "e7e5", "g2g4"]);
        let legal = game.legal_moves();
        let mate = legal
            .iter()
            .find(|mv| mv.from == sq("d8") && mv.to == sq("h4"))
            .expect("Qh4");
        assert_eq!(san(game.position(), &legal, *mate), "Qh4#");
    }

    #[test]
    fn san_marks_a_quiet_check_with_a_plus() {
        let game = game_at("7k/8/8/8/8/8/4R3/4K3 w - - 0 1");
        let legal = game.legal_moves();
        let check = legal
            .iter()
            .find(|mv| mv.from == sq("e2") && mv.to == sq("e8"))
            .expect("Re8 is legal");
        assert_eq!(san(game.position(), &legal, *check), "Re8+");
    }

    #[test]
    fn san_names_a_promotion() {
        let game = game_at("8/4P3/7k/8/8/8/8/4K3 w - - 0 1");
        let legal = game.legal_moves();
        let promo = legal
            .iter()
            .find(|mv| mv.from == sq("e7") && mv.promotion == Some(Kind::Queen))
            .expect("e8=Q is legal");
        assert_eq!(san(game.position(), &legal, *promo), "e8=Q");
    }

    #[test]
    fn uci_round_trips_through_the_stored_form() {
        let game = played(&["e2e4", "e7e5"]);
        let stored = game.to_stored().expect("a played game is stored");
        assert_eq!(stored, "v1 e2e4 e7e5");
        let back = Game::from_stored(Some(&stored));
        assert_eq!(back, game);
        assert_eq!(back.position().to_fen(), game.position().to_fen());
    }

    #[test]
    fn a_promotion_survives_storage_and_replay() {
        let mut game = game_at("8/4P3/7k/8/8/8/8/4K3 w - - 0 1");
        game.play(Move {
            from: sq("e7"),
            to: sq("e8"),
            promotion: Some(Kind::Queen),
        })
        .expect("legal");
        let stored = game.to_stored().expect("stored");
        assert!(
            stored.contains("e7e8q"),
            "the promotion kind is kept: {stored}"
        );
        // The stored form is move tokens only, so the replay re-derives the
        // position by playing the tokens — the same thing the app does, but
        // from this test's own starting position.
        let start = fen("8/4P3/7k/8/8/8/8/4K3 w - - 0 1");
        assert_eq!(Game::replay_from(start, Some(&stored)), game);
    }

    #[test]
    fn unreadable_storage_starts_a_fresh_game() {
        for bad in [
            None,
            Some(""),
            Some("v2 e2e4"),
            Some("garbage"),
            Some("v1 z9z9"),
            Some("v1 e2e4 x9x9"),
            Some("v1 e2e4 e2e4"),
            Some("v1 e2e4 rb e7e5"),
        ] {
            let game = Game::from_stored(bad);
            assert_eq!(game.position().to_fen(), START_FEN, "input: {bad:?}");
            assert!(!game.is_over(), "input: {bad:?}");
            assert!(
                game.to_stored().is_none(),
                "a fresh game writes nothing: {bad:?}"
            );
        }
    }

    #[test]
    fn a_resignation_survives_storage_and_replay() {
        let mut game = played(&["e2e4", "e7e5", "a2a3"]);
        game.resign();
        let stored = game.to_stored().expect("stored");
        assert!(stored.ends_with("rb"), "black resigned: {stored}");
        let back = Game::from_stored(Some(&stored));
        assert_eq!(back, game);
        assert_eq!(back.status_line(), game.status_line());
    }

    #[test]
    fn the_fen_parser_refuses_broken_input_without_panicking() {
        for bad in [
            "",
            "not a fen",
            // No turn field.
            "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR",
            // A rank one pawn short leaves the board short.
            "rnbqkbnr/ppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1",
            // A run longer than the rank.
            "9/8/8/8/8/8/8/4K3 w - - 0 1",
            // A zero run names no square.
            "0/8/8/8/8/8/8/4K3 w - - 0 1",
            // Not white or black.
            "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR x KQkq - 0 1",
            // Not a castling field.
            "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w X - 0 1",
            // Not a clock.
            "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - x 1",
            // A field too many.
            "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1 extra",
            // A rank boundary crossed mid-row.
            "rnbqkbnr/pppppppp3/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1",
            // An unknown letter.
            "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNX w KQkq - 0 1",
        ] {
            assert!(Position::from_fen(bad).is_none(), "{bad:?} parsed anyway");
        }
    }

    #[test]
    fn the_fen_parser_accepts_whole_empty_ranks_and_a_real_midgame() {
        // An empty board is legal placement, kings aside.
        assert!(Position::from_fen("6K1/8/8/8/8/8/8/6k1 w - - 0 1").is_some());
        // After 1. e4 c5 2. Nf3 d6 3. d4 cxd4 4. Nxd4 Nf6 5. Nc3 a6 (Najdorf).
        let pos = fen("rnbqkb1r/1p2pppp/p2p1n2/8/3NP3/2N5/PPP2PPP/R1BQKB1R w KQkq - 0 6");
        assert_eq!(pos.turn, Colour::White);
        assert_eq!(
            pos.piece_at(sq("d4")),
            Some(Piece::new(Colour::White, Kind::Knight))
        );
        assert_eq!(
            pos.piece_at(sq("a6")),
            Some(Piece::new(Colour::Black, Kind::Pawn))
        );
        assert_eq!(pos.halfmove, 0);
        assert_eq!(pos.fullmove, 6);
    }

    #[test]
    fn square_names_and_parses_agree_at_both_ends() {
        assert_eq!(square_name(0), "a8");
        assert_eq!(square_name(63), "h1");
        assert_eq!(square_name(sq("e4")), "e4");
        assert_eq!(square_name(sq("a1")), "a1");
        assert_eq!(parse_square("i1"), None);
        assert_eq!(parse_square("a9"), None);
        assert_eq!(parse_square("e"), None);
    }

    #[test]
    fn the_piece_letters_and_glyphs_are_total() {
        for kind in [
            Kind::Pawn,
            Kind::Knight,
            Kind::Bishop,
            Kind::Rook,
            Kind::Queen,
            Kind::King,
        ] {
            assert!(!kind.glyph().is_empty());
            assert_eq!(
                Kind::from_fen_char(Piece::new(Colour::White, kind).fen_char()),
                Some(kind)
            );
            assert_eq!(
                Kind::from_fen_char(Piece::new(Colour::Black, kind).fen_char()),
                Some(kind)
            );
        }
        assert_eq!(Kind::from_fen_char('x'), None);
    }

    #[test]
    fn castling_rights_render_in_fen_both_ways() {
        assert_eq!(Castling::all().to_fen(), "KQkq");
        assert_eq!(Castling::none().to_fen(), "-");
        let only = Castling {
            white_king: true,
            white_queen: false,
            black_king: false,
            black_queen: true,
        };
        assert_eq!(only.to_fen(), "Kq");
    }

    #[test]
    fn the_move_list_numbers_full_moves() {
        let game = played(&["e2e4", "e7e5", "g1f3"]);
        assert_eq!(game.move_list(), vec!["1. e4 e5", "2. Nf3"]);
    }

    /// A fresh timed game with one preset, unwrapped.
    fn timed(preset: &str) -> Game {
        let preset = TIME_PRESETS
            .iter()
            .find(|p| p.label == preset)
            .unwrap_or_else(|| panic!("no preset {preset}"));
        Game::with_time_control(preset.control)
    }

    /// Move the clock to `remaining` for the side on the move, as the tick
    /// would after that much thinking.
    fn burn(game: &mut Game, remaining: Millis) {
        let player = game.running().expect("a clock is running");
        let before = game.clock()[player.index()];
        assert!(remaining <= before, "cannot burn back up from {before}");
        let elapsed = before - remaining;
        assert_eq!(game.tick(elapsed, before), None);
    }

    #[test]
    fn the_time_presets_cover_unlimited_and_the_common_controls() {
        let labels: Vec<&str> = TIME_PRESETS.iter().map(|p| p.label).collect();
        assert_eq!(
            labels,
            [
                "Unlimited",
                "1+0",
                "3+0",
                "3+2",
                "5+0",
                "5+3",
                "10+0",
                "10+5",
                "15+10"
            ]
        );
        // Unlimited is the only untimed choice, and the selector's first.
        assert!(TIME_PRESETS[0].control.is_none());
        assert!(TIME_PRESETS[1..].iter().all(|p| p.control.is_some()));
        // Each label's digits are the control it carries: minutes+seconds.
        for preset in &TIME_PRESETS {
            let Some(control) = preset.control else {
                continue;
            };
            let (minutes, seconds) = preset
                .label
                .split_once('+')
                .expect("a label is minutes+increment");
            assert_eq!(
                control.initial,
                minutes.parse::<Millis>().expect("minutes") * 60_000
            );
            assert_eq!(
                control.increment,
                seconds.parse::<Millis>().expect("increment") * 1_000
            );
        }
        // The default is the 10+0 preset.
        assert_eq!(
            DEFAULT_TIME_CONTROL,
            TIME_PRESETS
                .iter()
                .find(|p| p.label == "10+0")
                .and_then(|p| p.control)
        );
    }

    #[test]
    fn format_time_reads_hms_ms_and_tenths() {
        assert_eq!(format_time(3_600_000), "1:00:00");
        assert_eq!(format_time(3_600_000 + 5 * 60_000 + 3_000), "1:05:03");
        assert_eq!(format_time(600_000), "10:00");
        assert_eq!(format_time(65_000), "1:05");
        assert_eq!(format_time(59_000), "00.0".replace("00.0", "59.0"));
        assert_eq!(format_time(9_999), "09.9");
        // Truncated, never rounded up, and never negative.
        assert_eq!(format_time(59_999), "59.9");
        assert_eq!(format_time(0), "00.0");
        assert_eq!(format_time(-5), "00.0");
    }

    #[test]
    fn an_untimed_game_has_no_clock_and_no_tick() {
        let mut game = Game::new();
        assert!(game.time_control().is_none());
        assert_eq!(game.clock(), [0, 0]);
        assert_eq!(game.running(), None);
        // A tick with no running clock does nothing and never flags.
        assert_eq!(game.tick(10_000, 0), None);
        play_named(&mut game, "e2", "e4");
        assert_eq!(game.running(), None);
        assert_eq!(game.time_forfeit(), None);
        assert_eq!(game.status_line(), "Black to move");
    }

    #[test]
    fn a_timed_game_starts_its_clock_only_with_the_first_move() {
        let mut game = timed("3+2");
        assert_eq!(game.clock(), [180_000, 180_000]);
        assert_eq!(game.running(), None);
        assert_eq!(
            game.status_line(),
            "White to move",
            "the clock is not running, so the status says nothing about time"
        );
        play_named(&mut game, "e2", "e4");
        assert_eq!(game.running(), Some(Colour::Black));
        assert_eq!(
            game.clock(),
            [182_000, 180_000],
            "the first mover was paid the increment and the clock passed"
        );
        assert_eq!(game.time_forfeit(), None);
    }

    #[test]
    fn the_running_clock_burns_down_and_the_mover_gains_the_increment() {
        let mut game = timed("3+2");
        play_named(&mut game, "e2", "e4"); // white: 180 + 2 = 182
        burn(&mut game, 100_000); // black thought 80 s
        assert_eq!(game.clock(), [182_000, 100_000]);
        play_named(&mut game, "e7", "e5"); // black: 100 + 2 = 102
        assert_eq!(game.running(), Some(Colour::White));
        assert_eq!(game.clock(), [182_000, 102_000]);
        burn(&mut game, 2_000); // white thought 180 s
        assert_eq!(game.clock(), [2_000, 102_000]);
        // Moving with 2 s left is still in time, and the increment lands on
        // top of what is left: 2 s + 2 s.
        play_named(&mut game, "d2", "d4");
        assert_eq!(game.clock(), [4_000, 102_000]);
        assert_eq!(game.outcome(), Outcome::Ongoing);
    }

    #[test]
    fn a_clock_that_runs_out_loses_on_time_and_ends_the_game() {
        let mut game = timed("1+0");
        play_named(&mut game, "e2", "e4");
        let black = game.running().expect("black's clock runs");
        assert_eq!(black, Colour::Black);
        // Black runs out: elapsed meets the reading.
        let flagged = game.tick(60_000, 60_000);
        assert_eq!(flagged, Some(Colour::Black));
        assert_eq!(game.time_forfeit(), Some(Colour::Black));
        assert_eq!(game.outcome(), Outcome::Won(Colour::White));
        assert!(game.is_over());
        assert_eq!(
            game.status_line(),
            "Black ran out of time \u{b7} White wins"
        );
        assert_eq!(game.clock(), [60_000, 0]);
        // Nothing more to tick, play, undo, or resign.
        assert_eq!(game.tick(1, 1), None);
        assert!(!game.can_undo());
        game.resign();
        assert_eq!(game.outcome(), Outcome::Won(Colour::White));
        game.undo();
        assert_eq!(game.time_forfeit(), Some(Colour::Black));
        assert!(game.play_uci("e7e5").is_err());
    }

    #[test]
    fn the_tick_is_measured_from_the_anchor_not_accumulated() {
        let mut game = timed("5+0");
        play_named(&mut game, "e2", "e4");
        let anchor_remaining = game.clock()[1];
        // One late tick of 2500 ms and many small ones of 2500 ms total must
        // leave the same reading.
        assert_eq!(game.tick(2_500, anchor_remaining), None);
        assert_eq!(game.clock()[1], 297_500);
        assert_eq!(game.tick(-50, anchor_remaining), None);
        assert_eq!(
            game.clock()[1],
            anchor_remaining,
            "a negative elapsed is clamped, not allowed to add time"
        );
    }

    #[test]
    fn undoing_a_move_gives_the_time_back() {
        let mut game = timed("3+2");
        play_named(&mut game, "e2", "e4"); // white 180 + 2 = 182
        burn(&mut game, 100_000); // black spent 80 s
        play_named(&mut game, "e7", "e5"); // black 100 + 2 = 102, white to move
        burn(&mut game, 50_000); // white spent 132 s
        let before_undo = game.clock();
        assert_eq!(before_undo, [50_000, 102_000]);
        game.undo(); // take back black's e5
        assert_eq!(
            game.clock(),
            [182_000, 100_000],
            "white's clock returns to its reading after e4, black's to the \
             reading before e5 — no increment for a move that was taken back"
        );
        assert_eq!(game.running(), Some(Colour::Black));
        game.undo();
        assert_eq!(game.clock(), [180_000, 180_000], "a fresh clock again");
        assert_eq!(game.running(), None);
    }

    #[test]
    fn a_resignation_ends_a_timed_game_and_says_so() {
        let mut game = timed("3+0");
        play_named(&mut game, "e2", "e4");
        play_named(&mut game, "e7", "e5");
        game.resign(); // white gives up
        assert_eq!(game.outcome(), Outcome::Won(Colour::Black));
        assert_eq!(game.status_line(), "White resigned \u{b7} Black wins");
        assert_eq!(game.running(), None);
        assert!(game.can_undo());
        // Undo takes the last move back with the resignation, as in an
        // untimed game: the board stands after e4, and Black's clock runs.
        game.undo();
        assert_eq!(game.status_line(), "Black to move");
        assert_eq!(game.running(), Some(Colour::Black));
    }

    #[test]
    fn a_timed_game_round_trips_through_storage() {
        let mut game = timed("3+2");
        play_named(&mut game, "e2", "e4");
        burn(&mut game, 100_000);
        play_named(&mut game, "e7", "e5");
        burn(&mut game, 50_000);
        let stored = game.to_stored().expect("a timed game is stored");
        assert!(
            stored.starts_with("v2 180000+2000 50000 102000 e2e4@180000 e7e5@100000"),
            "the stored form names the control, both clocks and each move's \
             reading before it: {stored}"
        );
        let back = Game::from_stored(Some(&stored));
        assert_eq!(back, game);
        assert_eq!(back.clock(), [50_000, 102_000]);
        assert_eq!(back.running(), Some(Colour::White));
    }

    #[test]
    fn a_time_loss_survives_storage_and_replay() {
        let mut game = timed("1+0");
        play_named(&mut game, "e2", "e4");
        assert_eq!(game.tick(60_000, 60_000), Some(Colour::Black));
        let stored = game.to_stored().expect("stored");
        assert!(stored.ends_with("tb"), "black ran out of time: {stored}");
        let back = Game::from_stored(Some(&stored));
        assert_eq!(back, game);
        assert_eq!(back.time_forfeit(), Some(Colour::Black));
        assert_eq!(back.outcome(), Outcome::Won(Colour::White));
    }

    #[test]
    fn a_timed_game_that_never_moved_writes_nothing() {
        let game = timed("5+0");
        assert!(game.to_stored().is_none());
    }

    #[test]
    fn a_timed_game_with_a_resignation_round_trips() {
        let mut game = timed("5+3");
        play_named(&mut game, "e2", "e4");
        game.resign(); // black resigns
        let stored = game.to_stored().expect("stored");
        assert!(stored.ends_with("rb"), "{stored}");
        let back = Game::from_stored(Some(&stored));
        assert_eq!(back, game);
        assert_eq!(back.outcome(), Outcome::Won(Colour::White));
    }

    #[test]
    fn corrupt_timed_storage_starts_a_fresh_game() {
        for bad in [
            // A v2 header without its clocks.
            Some("v2 180000+2000"),
            // A control outside the bounds.
            Some("v2 0+0 0 0"),
            Some("v2 99999999+0 0 0"),
            Some("v2 60000+99999999 60000 60000"),
            // Not a control at all.
            Some("v2 3min 60000 60000"),
            // A ply without its reading.
            Some("v2 180000+2000 182000 180000 e2e4"),
            // The reading claims more than the clock could hold.
            Some("v2 180000+2000 182000 180000 e2e4@999999999"),
            // A ply whose `before` is above the mover's clock: time gained
            // that the increment did not pay for.
            Some("v2 180000+2000 182000 180000 e2e4@500000"),
            // A clock in the header above what the plies could leave.
            Some("v2 180000+2000 182001 180000 e2e4@180000"),
            // An illegal move.
            Some("v2 180000+2000 182000 180000 e2e4@180000 e2e4@180000"),
            // Tokens after the ending.
            Some("v2 180000+2000 180000 180000 e2e4@180000 rb e7e5@180000"),
            // A time-forfeit ending for the wrong side: after e2e4 it is
            // the black side that could have run out, not white.
            Some("v2 180000+2000 182000 180000 e2e4@180000 tw"),
            // A time-forfeit token that is the last token but names a colour
            // whose clock was not zeroed in the header.
            Some("v2 180000+2000 182000 5000 e2e4@180000 tb"),
        ] {
            let game = Game::from_stored(bad);
            assert_eq!(
                game.position().to_fen(),
                START_FEN,
                "input: {bad:?} did not become a fresh game"
            );
            assert!(!game.is_over(), "input: {bad:?}");
            assert!(
                game.to_stored().is_none(),
                "a fresh game writes nothing: {bad:?}"
            );
        }
    }

    #[test]
    fn undo_over_a_link_takes_back_only_the_callers_own_move() {
        let mut game = played(&["e2e4"]);
        // Black is to move; the last mover is White.
        assert_eq!(game.last_mover(), Some(Colour::White));
        assert!(game.can_undo_as(Colour::White));
        assert!(!game.can_undo_as(Colour::Black));
        game.play_uci("e7e5").expect("legal");
        assert_eq!(game.last_mover(), Some(Colour::Black));
        assert!(game.can_undo_as(Colour::Black));
        assert!(!game.can_undo_as(Colour::White));
        // A fresh game has nothing for either side to take back.
        assert_eq!(Game::new().last_mover(), None);
        assert!(!Game::new().can_undo_as(Colour::White));
    }

    #[test]
    fn either_side_may_resign_across_a_link() {
        let mut game = played(&["e2e4"]);
        // Black is to move, but it is White — waiting — who resigns.
        game.resign_as(Colour::White);
        assert_eq!(game.outcome(), Outcome::Won(Colour::Black));
        assert_eq!(game.status_line(), "White resigned \u{b7} Black wins");
        // And the stored form replays back to the same ending.
        let stored = game.to_stored().expect("a move and an ending");
        assert_eq!(Game::from_stored(Some(&stored)), game);
    }

    #[test]
    fn a_time_out_report_ends_the_game_only_for_the_side_to_move() {
        let mut game = timed("1+0");
        game.play_uci("e2e4").expect("legal");
        // Black is to move: a report that White flagged is refused.
        assert!(!game.flag_as(Colour::White));
        assert!(!game.is_over());
        // The guest's device reports its own clock out while this one still
        // shows a fraction left: the report is accepted on its word, the
        // clock is zeroed here too, and both boards end the same game.
        assert!(game.clock()[1] > 0);
        assert!(game.flag_as(Colour::Black));
        assert_eq!(game.outcome(), Outcome::Won(Colour::White));
        assert_eq!(game.clock()[1], 0);
        assert_eq!(
            game.status_line(),
            "Black ran out of time \u{b7} White wins"
        );
        // A duplicate report changes nothing.
        assert!(!game.flag_as(Colour::Black));
        // An untimed game cannot be flagged at all.
        let mut untimed = played(&["e2e4"]);
        assert!(!untimed.flag_as(Colour::Black));
        assert!(!untimed.is_over());
        // And the flagged ending replays from storage to the same game.
        let stored = game.to_stored().expect("moves and an ending");
        assert_eq!(Game::from_stored(Some(&stored)), game);
    }

    #[test]
    fn a_time_control_token_round_trips() {
        for token in ["60000+0", "180000+2000", "900000+10000"] {
            let control = TimeControl::from_token(token).expect("a valid token");
            assert_eq!(control.to_token(), token);
        }
        for bad in ["", "60000", "0+0", "x+0", "60000+x", "60000+0+0"] {
            assert!(TimeControl::from_token(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn the_stored_timed_form_is_replayable_from_another_start() {
        // The replay helper is what the app uses, from an explicit start; the
        // timed replay takes the same explicit start.
        let mut game = Game::from_position(
            fen("4k3/pppppppp/8/8/8/8/PPPPPPPP/4K3 w - - 0 1"),
            Some(TimeControl {
                initial: 60_000,
                increment: 1_000,
            }),
        );
        game.play_uci("e2e4").expect("legal");
        let stored = game.to_stored().expect("stored");
        let back = Game::replay_from(
            fen("4k3/pppppppp/8/8/8/8/PPPPPPPP/4K3 w - - 0 1"),
            Some(&stored),
        );
        assert_eq!(back, game);
    }
}
