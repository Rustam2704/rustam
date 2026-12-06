//! The look of the window: which colour, picture and font every part of it takes.
//!
//! Who owns what:
//! - the names: the code of the window names a [`Role`] (a colour) or a [`Picture`]; it never writes a colour as numbers.
//!   The two tables below (`base_table!`, `role_table!`) are the only place where a colour of the built-in look is
//!   written; a new role is one new line there and does not compile without its key, default, relation and meaning;
//! - the values: a [`Style`]. The built-in one holds the table's defaults. A user's one is a folder
//!   `<config>/rustam/styles/<id>/` with `style.toml` and `pictures/`, which no update of the program writes to. The file
//!   gives a few base colours ([`Base`]); every role it does not give is worked out from ITS base colours by the role's
//!   [`Relation`] (`derived`), so a role added by a later version lands in the user's palette by itself, and a file that
//!   changes nothing is the built-in look to the byte;
//! - which style is in force: the thread-local `THREAD_STYLE`, set by [`set`] from ONE place (where the window takes its
//!   settings). The window is single-threaded; a thread that never set one (a test, a worker) has the built-in style, and
//!   after [`strict`] a debug build panics when such a thread asks for a colour;
//! - reading a style never fails: what cannot be taken is skipped and told as a [`Problem`]; old key names are found
//!   through [`ALIASES`], so a renamed role keeps the user's line working.
use std::cell::RefCell;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const fn rgb(self) -> [u8; 3] { [self.r, self.g, self.b] }
    pub const fn rgba(self) -> [u8; 4] { [self.r, self.g, self.b, self.a] }
    pub const fn with_alpha(self, a: u8) -> Self { Self { a, ..self } }

    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim().strip_prefix('#')?;
        if !text.bytes().all(|b| b.is_ascii_hexdigit()) { return None; }
        let (r, g, b, a) = match text.len() {
            3 => {
                let v = u16::from_str_radix(text, 16).ok()?;
                (((v >> 8) as u8 & 15) * 17, ((v >> 4) as u8 & 15) * 17, (v as u8 & 15) * 17, 255)
            }
            6 => {
                let v = u32::from_str_radix(text, 16).ok()?;
                ((v >> 16) as u8, (v >> 8) as u8, v as u8, 255)
            }
            8 => {
                let v = u32::from_str_radix(text, 16).ok()?;
                ((v >> 24) as u8, (v >> 16) as u8, (v >> 8) as u8, v as u8)
            }
            _ => return None,
        };
        Some(Self { r, g, b, a })
    }

    pub fn to_hex(self) -> String {
        if self.a == 255 { format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b) }
        else { format!("#{:02X}{:02X}{:02X}{:02X}", self.r, self.g, self.b, self.a) }
    }
}

const fn hex(v: u32) -> Color {
    Color { r: (v >> 24) as u8, g: (v >> 16) as u8, b: (v >> 8) as u8, a: v as u8 }
}

const fn opaque(v: u32) -> Color { hex((v << 8) | 255) }

/// How a colour is worked out when the file does not give it. One enum serves both tables.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Relation {
    /// Base colours only: one of the three a style stands on.
    Root,
    Is(Base),
    Mix(Base, Base),
    Fixed,
    /// Not derived, but it has two built-in values: the default on a dark ground and `light` on a light one.
    /// `ground` is the base colour whose lightness decides.
    Polar(Base, Color),
    /// Black or white, whichever reads better over the base colour (the larger WCAG contrast ratio).
    Contrast(Base),
}

macro_rules! base_table {
    ($( $variant:ident, $section:literal, $key:literal, $default:expr, $relation:expr, $meaning:literal; )*) => {
        #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
        #[repr(usize)]
        pub enum Base { $( $variant, )* }
        impl Base {
            pub const COUNT: usize = [$(stringify!($variant)),*].len();
            pub const ALL: [Self; Self::COUNT] = [$(Self::$variant,)*];
            pub const fn section(self) -> &'static str { match self { $(Self::$variant => $section,)* } }
            pub const fn key(self) -> &'static str { match self { $(Self::$variant => $key,)* } }
            pub const fn default(self) -> Color { match self { $(Self::$variant => $default,)* } }
            pub const fn relation(self) -> Relation { match self { $(Self::$variant => $relation,)* } }
            pub const fn meaning(self) -> &'static str { match self { $(Self::$variant => $meaning,)* } }
        }
    };
}

// A base colour a file does not give is worked out by its relation from the file's roots (`resolve_base`): a relation
// may name only a root, and `Polar` only a root or `TerminalBackground` (which stands before `TerminalText`).
base_table! {
    Background, "base", "background", opaque(0x000000), Relation::Root, "The ground of the window and of the session column";
    Surface, "base", "surface", opaque(0x0E1114), Relation::Mix(Base::Background, Base::Text), "The ground of the panels";
    Raised, "base", "raised", opaque(0x181D21), Relation::Mix(Base::Background, Base::Text), "The ground of menus, dialogs and popups";
    Text, "base", "text", opaque(0xD8D8D8), Relation::Root, "The text";
    Muted, "base", "muted", opaque(0x8A8A8A), Relation::Mix(Base::Background, Base::Text), "The dimmed text";
    Accent, "base", "accent", opaque(0x1BA7E9), Relation::Root, "The accent: the chosen, the suggested, the links";
    Edge, "base", "edge", opaque(0x3A4249), Relation::Mix(Base::Background, Base::Text), "The thin edges of fields, popups and buttons";
    Danger, "base", "danger", opaque(0xF06A60), Relation::Polar(Base::Background, opaque(0xC92A2A)), "The red of an error and of a dangerous item";
    Alert, "base", "alert", opaque(0xC41E24), Relation::Fixed, "The strong red of a strip that asks for attention";
    Warn, "base", "warn", opaque(0xF08A3C), Relation::Polar(Base::Background, opaque(0xC2410C)), "The orange of a warning";
    Ok, "base", "ok", opaque(0x52C878), Relation::Polar(Base::Background, opaque(0x2B8A3E)), "The green of a thing done";
    Busy, "base", "busy", opaque(0xE8C547), Relation::Polar(Base::Background, opaque(0xB7791F)), "The yellow of a thing at work";
    Selection, "base", "selection", opaque(0x3584E4), Relation::Fixed, "The colour under selected text";
    OnAccent, "base", "on_accent", opaque(0x000000), Relation::Contrast(Base::Accent), "The text over an accent fill";
    OnStrong, "base", "on_strong", opaque(0xFFFFFF), Relation::Fixed, "The text and the marks over a strong coloured fill";
    Shadow, "base", "shadow", opaque(0x000000), Relation::Fixed, "The shade laid over the window under a dialog or a picture";
    TerminalBackground, "terminal", "background", opaque(0x000000), Relation::Is(Base::Background), "The ground of the terminal";
    TerminalText, "terminal", "text", opaque(0x348CD2), Relation::Polar(Base::TerminalBackground, opaque(0x1B5E9E)), "The plain text of the terminal";
}

macro_rules! role_table {
    ($( $variant:ident, $section:literal, $key:literal, $default:expr, $relation:expr, $meaning:literal; )*) => {
        #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
        #[repr(usize)]
        pub enum Role { $( $variant, )* }
        impl Role {
            pub const COUNT: usize = [$(stringify!($variant)),*].len();
            pub const ALL: [Self; Self::COUNT] = [$(Self::$variant,)*];
            pub const fn section(self) -> &'static str { match self { $(Self::$variant => $section,)* } }
            pub const fn key(self) -> &'static str { match self { $(Self::$variant => $key,)* } }
            pub const fn default(self) -> Color { match self { $(Self::$variant => $default,)* } }
            pub const fn relation(self) -> Relation { match self { $(Self::$variant => $relation,)* } }
            pub const fn meaning(self) -> &'static str { match self { $(Self::$variant => $meaning,)* } }
        }
    };
}

role_table! {
    Ground, "colors", "ground", opaque(0x000000), Relation::Is(Base::Background), "The ground of the window";
    Panel, "colors", "panel", opaque(0x0E1114), Relation::Is(Base::Surface), "The ground of a panel";
    PanelDeep, "colors", "panel_deep", opaque(0x0B0F13), Relation::Mix(Base::Background, Base::Surface), "The ground of a list that opens from a bar";
    Popup, "colors", "popup", opaque(0x181D21), Relation::Is(Base::Raised), "The ground of a menu, a dialog, a picker";
    MenuGround, "colors", "menu_ground", opaque(0x161A1E), Relation::Mix(Base::Surface, Base::Raised), "The ground of the account menu and of a bar's list";
    WorkGround, "colors", "work_ground", opaque(0x090D11), Relation::Mix(Base::Background, Base::Surface), "The ground of the work area";
    Lane, "colors", "lane", opaque(0x0C0F12), Relation::Mix(Base::Background, Base::Surface), "The ground of the notice lane and of the draft strip";
    SessionGround, "colors", "session_ground", opaque(0x000000), Relation::Is(Base::Background), "The ground of the session column";
    Accent, "colors", "accent", opaque(0x1BA7E9), Relation::Is(Base::Accent), "The accent";
    AccentHover, "colors", "accent_hover", opaque(0x52BFF1), Relation::Mix(Base::Accent, Base::OnStrong), "An accent button under the pointer";
    AccentDisabled, "colors", "accent_disabled", opaque(0x124660), Relation::Mix(Base::Background, Base::Accent), "An accent button that is off";
    Text, "colors", "text", opaque(0xD8D8D8), Relation::Is(Base::Text), "The text";
    TextMuted, "colors", "text_muted", opaque(0x8A8A8A), Relation::Is(Base::Muted), "The dimmed text";
    HintAction, "colors", "hint_action", hex(0xF0C850A8), Relation::Mix(Base::Warn, Base::Busy), "What a key does in a hint («Ctrl+Enter = Send»): a soft yellow, since blue is the links'";
    TextDisabled, "colors", "text_disabled", opaque(0x787A7C), Relation::Mix(Base::Raised, Base::Text), "The label of a menu item that is off";
    TextOnAccent, "colors", "text_on_accent", opaque(0x000000), Relation::Is(Base::OnAccent), "The text over an accent fill";
    TextOnStrong, "colors", "text_on_strong", opaque(0xFFFFFF), Relation::Is(Base::OnStrong), "The text over a strong coloured fill";
    Edge, "colors", "edge", opaque(0x3A4249), Relation::Is(Base::Edge), "The one-pixel edge of popups, fields and buttons";
    Separator, "colors", "separator", opaque(0x282D32), Relation::Mix(Base::Surface, Base::Edge), "A separating line";
    Frame, "colors", "frame", opaque(0x282E34), Relation::Mix(Base::Surface, Base::Edge), "The frame around the work area";
    CheckEdge, "colors", "check_edge", opaque(0x5A646C), Relation::Mix(Base::Edge, Base::Muted), "The edge of an empty check mark";
    FocusRing, "colors", "focus_ring", hex(0x1BA7E980), Relation::Is(Base::Accent), "The ring of the keyboard focus";
    FocusRingOnAccent, "colors", "focus_ring_on_accent", hex(0xFFFFFFD9), Relation::Is(Base::OnStrong), "The ring of the keyboard focus over an accent fill";
    Danger, "colors", "danger", opaque(0xF06A60), Relation::Is(Base::Danger), "The red of an error and of a dangerous item";
    Warn, "colors", "warn", opaque(0xF08A3C), Relation::Is(Base::Warn), "The orange of a warning";
    Hover, "colors", "hover", opaque(0x1C323E), Relation::Mix(Base::Raised, Base::Accent), "A button, a menu item or a choice under the pointer";
    Pressed, "colors", "pressed", opaque(0x144157), Relation::Mix(Base::Surface, Base::Accent), "A pressed button, menu item or choice";
    Selected, "colors", "selected", opaque(0x0D3449), Relation::Mix(Base::Background, Base::Accent), "A selected row, a chosen choice";
    RowHover, "colors", "row_hover", opaque(0x1C2B32), Relation::Mix(Base::Surface, Base::Accent), "A flat row under the pointer";
    RowPressed, "colors", "row_pressed", opaque(0x183A4B), Relation::Mix(Base::Surface, Base::Accent), "A pressed flat row";
    Choice, "colors", "choice", opaque(0x121C22), Relation::Mix(Base::Surface, Base::Accent), "A choice that is not chosen";
    ChosenHover, "colors", "chosen_hover", opaque(0x184C66), Relation::Mix(Base::Surface, Base::Accent), "A chosen choice under the pointer";
    Button, "colors", "button", opaque(0x1E262C), Relation::Mix(Base::Raised, Base::Edge), "A dialog's button";
    DangerButton, "colors", "danger_button", opaque(0x4E2020), Relation::Mix(Base::Surface, Base::Danger), "A dialog's dangerous button";
    DangerButtonHover, "colors", "danger_button_hover", opaque(0x682826), Relation::Mix(Base::Surface, Base::Danger), "A dangerous button under the pointer";
    DangerButtonPressed, "colors", "danger_button_pressed", opaque(0x82302C), Relation::Mix(Base::Surface, Base::Danger), "A pressed dangerous button";
    Field, "colors", "field", opaque(0x171B1F), Relation::Mix(Base::Surface, Base::Raised), "The ground of a text field";
    FieldHover, "colors", "field_hover", opaque(0x1C2126), Relation::Mix(Base::Raised, Base::Edge), "A text field under the pointer";
    TileHover, "colors", "tile_hover", opaque(0x14181C), Relation::Mix(Base::Surface, Base::Raised), "A picker's tile under the pointer";
    Tip, "colors", "tip", opaque(0x20282E), Relation::Mix(Base::Raised, Base::Edge), "The ground of a tooltip and of a toast";
    Scrim, "colors", "scrim", hex(0x00000078), Relation::Is(Base::Shadow), "The shade over the window under a folded-out panel";
    ModalDim, "colors", "modal_dim", hex(0x000000A0), Relation::Is(Base::Shadow), "The shade over the window under a dialog";
    TextSelection, "colors", "text_selection", hex(0x3584E44D), Relation::Is(Base::Selection), "The colour under selected text of a field";
    TextSelectionUnfocused, "colors", "text_selection_unfocused", hex(0xFFFFFF1A), Relation::Is(Base::Text), "Selected text of a field without the focus";
    ReaderSelection, "colors", "reader_selection", opaque(0x264F78), Relation::Mix(Base::Surface, Base::Selection), "The colour under selected text of a conversation";
    FindCurrent, "colors", "find_current", opaque(0xBE8C1E), Relation::Mix(Base::Background, Base::Busy), "The current find of a search";
    FindOther, "colors", "find_other", opaque(0x6B5420), Relation::Mix(Base::Background, Base::Busy), "The other finds of a search";
    ProjectHover, "colors", "project_hover", opaque(0x282828), Relation::Mix(Base::Background, Base::Text), "A row of the project column under the pointer";
    ProjectLine, "colors", "project_line", opaque(0x1F1F1F), Relation::Mix(Base::Background, Base::Text), "The line under a row of the project column";
    RailLine, "colors", "rail_line", opaque(0x1C1C1C), Relation::Mix(Base::Background, Base::Text), "The line under a row of the rail";
    RailSelected, "colors", "rail_selected", opaque(0x14384A), Relation::Mix(Base::Background, Base::Accent), "The chosen project in the rail";
    SectionHeader, "colors", "section_header", opaque(0x161616), Relation::Mix(Base::Background, Base::Text), "The header of a section of a column";
    SectionHeaderHover, "colors", "section_header_hover", opaque(0x242424), Relation::Mix(Base::Background, Base::Text), "A section header under the pointer";
    SessionHover, "colors", "session_hover", opaque(0x242424), Relation::Mix(Base::Background, Base::Text), "A row of the session column under the pointer";
    SessionSelected, "colors", "session_selected", opaque(0x14384A), Relation::Mix(Base::Background, Base::Accent), "The chosen row of the session column";
    StatusWorking, "colors", "status_working", opaque(0xE8C547), Relation::Is(Base::Busy), "The dot of a session at work";
    StatusBlocked, "colors", "status_blocked", opaque(0xF08A3C), Relation::Is(Base::Warn), "The dot of a session that waits for an answer";
    StatusDone, "colors", "status_done", opaque(0x52C878), Relation::Is(Base::Ok), "The dot of a session that has finished";
    StatusGone, "colors", "status_gone", opaque(0x696F75), Relation::Mix(Base::Surface, Base::Muted), "The dot of a session that is gone";
    StatusIdle, "colors", "status_idle", opaque(0x1BA7E9), Relation::Is(Base::Accent), "The dot of an idle session";
    UsageLow, "colors", "usage_low", opaque(0x1BA7E9), Relation::Is(Base::Accent), "The usage ring up to a quarter";
    UsageMid, "colors", "usage_mid", opaque(0x52C878), Relation::Is(Base::Ok), "The usage ring up to a half";
    UsageHigh, "colors", "usage_high", opaque(0xE8C547), Relation::Is(Base::Busy), "The usage ring up to three quarters";
    UsageFull, "colors", "usage_full", opaque(0xE5484D), Relation::Mix(Base::Alert, Base::Danger), "The usage ring over three quarters";
    UsageTrack, "colors", "usage_track", opaque(0x2A2A2A), Relation::Mix(Base::Background, Base::Text), "The track of a usage ring and bar";
    BarStrip, "colors", "bar_strip", opaque(0x1C242C), Relation::Mix(Base::Raised, Base::Edge), "The strip of the bar over the terminal";
    AskSend, "colors", "ask_send", opaque(0x0B4A68), Relation::Mix(Base::Background, Base::Accent), "A question's Send";
    AskSendAll, "colors", "ask_send_all", opaque(0x126EA0), Relation::Mix(Base::Shadow, Base::Accent), "The set's Send all";
    AskSendAllHover, "colors", "ask_send_all_hover", opaque(0x1984BD), Relation::Mix(Base::Shadow, Base::Accent), "Send all under the pointer";
    AskDismissAll, "colors", "ask_dismiss_all", opaque(0x3A4752), Relation::Mix(Base::Shadow, Base::Muted), "The set's Dismiss all";
    AskDismissAllHover, "colors", "ask_dismiss_all_hover", opaque(0x485764), Relation::Mix(Base::Shadow, Base::Muted), "Dismiss all under the pointer";
    ChatNote, "colors", "chat_note", opaque(0xE6AA5A), Relation::Mix(Base::Warn, Base::Busy), "A note of the chat panel";
    ChatPlateYou, "colors", "chat_plate_you", opaque(0x102A3A), Relation::Mix(Base::Surface, Base::Accent), "The plate under the owner's message";
    ChatPlateClaude, "colors", "chat_plate_claude", opaque(0x181D22), Relation::Is(Base::Raised), "The plate under the agent's message";
    ChatPlateOther, "colors", "chat_plate_other", opaque(0x121518), Relation::Mix(Base::Surface, Base::Raised), "The plate under any other message";
    ChatButton, "colors", "chat_button", opaque(0x204A6E), Relation::Mix(Base::Surface, Base::Selection), "A button of the chat panel";
    ChatButtonHover, "colors", "chat_button_hover", opaque(0x2A5C88), Relation::Mix(Base::Surface, Base::Selection), "A chat button under the pointer";
    CodeBlock, "colors", "code_block", opaque(0x0D1013), Relation::Mix(Base::Background, Base::Surface), "The plate under a block of code";
    CodeInline, "colors", "code_inline", opaque(0x282E34), Relation::Mix(Base::Surface, Base::Edge), "The plate under a piece of code in a line";
    GalleryPlate, "colors", "gallery_plate", opaque(0x1C2227), Relation::Mix(Base::Raised, Base::Edge), "The plate under a thumbnail";
    GalleryBackdrop, "colors", "gallery_backdrop", hex(0x080A0CEB), Relation::Is(Base::Shadow), "The shade under a picture shown large";
    GalleryLight, "colors", "gallery_light", opaque(0xE8ECEF), Relation::Is(Base::OnStrong), "The marks over a picture shown large";
    MemoryAmber, "colors", "memory_amber", opaque(0xF0B040), Relation::Mix(Base::Warn, Base::Busy), "The amber of the memory strip";
    MemoryStrip, "colors", "memory_strip", opaque(0x2A1F0C), Relation::Mix(Base::Background, Base::Warn), "The ground of the memory strip";
    MemoryText, "colors", "memory_text", opaque(0xBE9650), Relation::Mix(Base::Shadow, Base::Busy), "The text of the memory strip";
    NoticeStrip, "colors", "notice_strip", opaque(0x545A62), Relation::Is(Base::Muted), "The grey notice strip";
    NoticeStripHover, "colors", "notice_strip_hover", opaque(0x42474E), Relation::Is(Base::Muted), "The grey strip under the pointer";
    NoticeButtonHover, "colors", "notice_button_hover", opaque(0xE2E6EA), Relation::Mix(Base::OnStrong, Base::Shadow), "The grey strip's button under the pointer";
    NoticeButtonPressed, "colors", "notice_button_pressed", opaque(0xCCD1D6), Relation::Mix(Base::OnStrong, Base::Shadow), "The grey strip's pressed button";
    StripButton, "colors", "strip_button", opaque(0xFFFFFF), Relation::Is(Base::OnStrong), "The button of a notice strip";
    PermitStrip, "colors", "permit_strip", opaque(0xC41E24), Relation::Is(Base::Alert), "The red strip of a session that asks";
    PermitStripHover, "colors", "permit_strip_hover", opaque(0x8C1218), Relation::Mix(Base::Shadow, Base::Alert), "The red strip under the pointer";
    PermitRow, "colors", "permit_row", opaque(0x5C1014), Relation::Mix(Base::Background, Base::Alert), "The row of a session that asks";
    PermitButtonHover, "colors", "permit_button_hover", opaque(0xFFE1E1), Relation::Mix(Base::OnStrong, Base::Alert), "The red strip's button under the pointer";
    PermitButtonPressed, "colors", "permit_button_pressed", opaque(0xF0C8C8), Relation::Mix(Base::OnStrong, Base::Alert), "The red strip's pressed button";
    PermitBadge, "colors", "permit_badge", opaque(0xEB3434), Relation::Mix(Base::Alert, Base::Danger), "The count of sessions that ask";
    IconPlate, "colors", "icon_plate", opaque(0x213843), Relation::Mix(Base::Raised, Base::Accent), "The plate under a letter icon without a colour of its own";
    IconGround, "colors", "icon_ground", opaque(0x141414), Relation::Mix(Base::Background, Base::Text), "The round plate under a project's emoji";
    IconLetter, "colors", "icon_letter", opaque(0xE3EFF5), Relation::Is(Base::Text), "The letter of a letter icon without a colour of its own";
    ScrollSlider, "colors", "scroll_slider", opaque(0xFFFFFF), Relation::Is(Base::Text), "The slider of a list's scroll bar";
    ScrollOutline, "colors", "scroll_outline", opaque(0x00000C), Relation::Is(Base::Background), "The outline of a list's scroll slider";
    Plate1, "colors", "plate_1", opaque(0x5E81AC), Relation::Fixed, "A project's letter icon, colour 1 of 9";
    Plate2, "colors", "plate_2", opaque(0x81A173), Relation::Fixed, "A project's letter icon, colour 2 of 9";
    Plate3, "colors", "plate_3", opaque(0xBE7D5A), Relation::Fixed, "A project's letter icon, colour 3 of 9";
    Plate4, "colors", "plate_4", opaque(0x966EA0), Relation::Fixed, "A project's letter icon, colour 4 of 9";
    Plate5, "colors", "plate_5", opaque(0x569494), Relation::Fixed, "A project's letter icon, colour 5 of 9";
    Plate6, "colors", "plate_6", opaque(0xB0626C), Relation::Fixed, "A project's letter icon, colour 6 of 9";
    Plate7, "colors", "plate_7", opaque(0xA08C4E), Relation::Fixed, "A project's letter icon, colour 7 of 9";
    Plate8, "colors", "plate_8", opaque(0x6C78AA), Relation::Fixed, "A project's letter icon, colour 8 of 9";
    Plate9, "colors", "plate_9", opaque(0x788278), Relation::Fixed, "A project's letter icon, colour 9 of 9";
    TermBackground, "terminal", "background", opaque(0x000000), Relation::Is(Base::TerminalBackground), "The ground of the terminal";
    TermText, "terminal", "text", opaque(0x348CD2), Relation::Is(Base::TerminalText), "The plain text of the terminal";
    TermCursor, "terminal", "cursor", opaque(0xF3F3F3), Relation::Polar(Base::TerminalBackground, opaque(0x0C0C0C)), "The block cursor";
    TermCursorText, "terminal", "cursor_text", opaque(0x0C0C0C), Relation::Polar(Base::TerminalBackground, opaque(0xF3F3F3)), "The letter under the block cursor";
    TermSelection, "terminal", "selection", opaque(0xF3F3F3), Relation::Polar(Base::TerminalBackground, opaque(0x0C0C0C)), "The ground of selected text";
    TermSelectionText, "terminal", "selection_text", opaque(0x0C0C0C), Relation::Polar(Base::TerminalBackground, opaque(0xF3F3F3)), "Selected text";
    TermHighlight, "terminal", "highlight", hex(0xF3F3F347), Relation::Polar(Base::TerminalBackground, hex(0x0C0C0C30)), "The veil over the highlighted input box";
    TermMark, "terminal", "mark", opaque(0x4070A8), Relation::Fixed, "The tint of marked lines";
    TermBarTrough, "terminal", "bar_trough", opaque(0x000000), Relation::Is(Base::TerminalBackground), "The trough of the terminal's scroll bar";
    TermBarLine, "terminal", "bar_line", opaque(0x1F1F1F), Relation::Mix(Base::TerminalBackground, Base::Muted), "The line beside the terminal's scroll bar";
    TermBarSlider, "terminal", "bar_slider", opaque(0x3A4048), Relation::Is(Base::Edge), "The slider of the terminal's scroll bar";
    TermBarSliderHover, "terminal", "bar_slider_hover", opaque(0x5A6068), Relation::Mix(Base::Edge, Base::Muted), "The slider under the pointer";
    TermStatus, "terminal", "status", opaque(0x1C2430), Relation::Mix(Base::Raised, Base::Edge), "The status line at the terminal's bottom";
    TermStatusText, "terminal", "status_text", opaque(0xE6EFF5), Relation::Is(Base::Text), "The text of the status line";
    Ansi0, "terminal", "ansi_0", opaque(0x000000), Relation::Polar(Base::TerminalBackground, opaque(0x1F2328)), "ANSI 0, black";
    Ansi1, "terminal", "ansi_1", opaque(0xB21227), Relation::Polar(Base::TerminalBackground, opaque(0xCF222E)), "ANSI 1, red";
    Ansi2, "terminal", "ansi_2", opaque(0x119618), Relation::Polar(Base::TerminalBackground, opaque(0x116329)), "ANSI 2, green";
    Ansi3, "terminal", "ansi_3", opaque(0xAE910B), Relation::Polar(Base::TerminalBackground, opaque(0x9A6700)), "ANSI 3, yellow";
    Ansi4, "terminal", "ansi_4", opaque(0x0036CF), Relation::Polar(Base::TerminalBackground, opaque(0x0969DA)), "ANSI 4, blue";
    Ansi5, "terminal", "ansi_5", opaque(0x7B1994), Relation::Polar(Base::TerminalBackground, opaque(0x8250DF)), "ANSI 5, magenta";
    Ansi6, "terminal", "ansi_6", opaque(0x348CD2), Relation::Polar(Base::TerminalBackground, opaque(0x1B7C83)), "ANSI 6, cyan";
    Ansi7, "terminal", "ansi_7", opaque(0xB8BCC3), Relation::Polar(Base::TerminalBackground, opaque(0x6E7781)), "ANSI 7, white";
    Ansi8, "terminal", "ansi_8", opaque(0x6A6F75), Relation::Polar(Base::TerminalBackground, opaque(0x57606A)), "ANSI 8, bright black";
    Ansi9, "terminal", "ansi_9", opaque(0xD04558), Relation::Polar(Base::TerminalBackground, opaque(0xA40E26)), "ANSI 9, bright red";
    Ansi10, "terminal", "ansi_10", opaque(0x14B716), Relation::Polar(Base::TerminalBackground, opaque(0x1A7F37)), "ANSI 10, bright green";
    Ansi11, "terminal", "ansi_11", opaque(0xE0DEA0), Relation::Polar(Base::TerminalBackground, opaque(0x7D4E00)), "ANSI 11, bright yellow";
    Ansi12, "terminal", "ansi_12", opaque(0x3571F1), Relation::Polar(Base::TerminalBackground, opaque(0x218BFF)), "ANSI 12, bright blue";
    Ansi13, "terminal", "ansi_13", opaque(0xA20599), Relation::Polar(Base::TerminalBackground, opaque(0xA475F9)), "ANSI 13, bright magenta";
    Ansi14, "terminal", "ansi_14", opaque(0x58C5CC), Relation::Polar(Base::TerminalBackground, opaque(0x3192AA)), "ANSI 14, bright cyan";
    Ansi15, "terminal", "ansi_15", opaque(0xDADEE5), Relation::Polar(Base::TerminalBackground, opaque(0x8C959F)), "ANSI 15, bright white";
}

impl Role {
    pub const fn ansi(i: usize) -> Self {
        [Self::Ansi0, Self::Ansi1, Self::Ansi2, Self::Ansi3, Self::Ansi4, Self::Ansi5, Self::Ansi6, Self::Ansi7, Self::Ansi8, Self::Ansi9, Self::Ansi10, Self::Ansi11, Self::Ansi12, Self::Ansi13, Self::Ansi14, Self::Ansi15][i % 16]
    }
    pub const fn plate(i: usize) -> Self {
        [Self::Plate1, Self::Plate2, Self::Plate3, Self::Plate4, Self::Plate5, Self::Plate6, Self::Plate7, Self::Plate8, Self::Plate9][i % 9]
    }
    pub fn color(self) -> Color { THREAD_STYLE.with(|cell| { let state = cell.borrow(); state.check(); state.style.color(self) }) }
    pub fn rgb(self) -> [u8; 3] { self.color().rgb() }
    pub fn rgba(self) -> [u8; 4] { self.color().rgba() }
}

/// A ground is light when its weighted brightness is above the middle.
fn is_light(color: Color) -> bool {
    0.299 * f64::from(color.r) + 0.587 * f64::from(color.g) + 0.114 * f64::from(color.b) > 127.5
}

/// The WCAG relative luminance of a colour.
fn luminance(color: Color) -> f64 {
    let [r, g, b] = color.rgb().map(|c| {
        let c = f64::from(c) / 255.0;
        if c <= 0.03928 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    });
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// The WCAG contrast ratio of two colours (1 to 21).
fn contrast_ratio(a: Color, b: Color) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Works a colour out by its relation from the resolved base colours (`default` is the table's built-in value).
fn derived(default: Color, relation: Relation, base: &[Color; Base::COUNT]) -> Color {
    let rgb: [u8; 3] = match relation {
        Relation::Fixed | Relation::Root => return default,
        Relation::Polar(ground, light) => return if is_light(base[ground as usize]) { light } else { default },
        Relation::Contrast(over) => {
            let over = base[over as usize];
            let black = Color { r: 0, g: 0, b: 0, a: 255 };
            let white = Color { r: 255, g: 255, b: 255, a: 255 };
            let pick = if contrast_ratio(black, over) >= contrast_ratio(white, over) { black } else { white };
            return pick.with_alpha(default.a);
        }
        Relation::Is(anchor) => {
            let old = anchor.default().rgb();
            let new = base[anchor as usize].rgb();
            std::array::from_fn(|i| (i32::from(new[i]) + i32::from(default.rgb()[i]) - i32::from(old[i])).clamp(0, 255) as u8)
        }
        Relation::Mix(a, b) => {
            let old_a = a.default().rgb().map(f64::from);
            let old_b = b.default().rgb().map(f64::from);
            let old_d = default.rgb().map(f64::from);
            let delta = std::array::from_fn::<_, 3, _>(|i| old_b[i] - old_a[i]);
            let denominator: f64 = delta.iter().map(|d| d * d).sum();
            let t = if denominator == 0.0 { 0.0 } else {
                (0..3).map(|i| (old_d[i] - old_a[i]) * delta[i]).sum::<f64>() / denominator
            }.clamp(0.0, 1.0);
            let new_a = base[a as usize].rgb().map(f64::from);
            let new_b = base[b as usize].rgb().map(f64::from);
            std::array::from_fn(|i| {
                let old_rule = old_a[i] + t * delta[i];
                let new_rule = new_a[i] + t * (new_b[i] - new_a[i]);
                (new_rule + old_d[i] - old_rule).round().clamp(0.0, 255.0) as u8
            })
        }
    };
    Color { r: rgb[0], g: rgb[1], b: rgb[2], a: default.a }
}

/// The base colours in force: the roots first (given or default), then every other one, which is the file's value or
/// is worked out from the roots by its relation, as a role is.
fn resolve_base(given: &[Option<Color>; Base::COUNT]) -> [Color; Base::COUNT] {
    let mut out = Base::ALL.map(Base::default);
    for base in Base::ALL.into_iter().filter(|b| b.relation() == Relation::Root) {
        out[base as usize] = given[base as usize].unwrap_or(base.default());
    }
    // `TerminalBackground` stands before `TerminalText` in the table, so the one that `Polar` names is ready.
    for base in Base::ALL.into_iter().filter(|b| b.relation() != Relation::Root) {
        out[base as usize] = given[base as usize].unwrap_or_else(|| derived(base.default(), base.relation(), &out));
    }
    out
}

macro_rules! picture_table {
    ($( $variant:ident, $stem:literal, [$($extension:literal),+]; )*) => {
        #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
        #[repr(usize)]
        pub enum Picture { $($variant,)* }
        impl Picture {
            pub const COUNT: usize = [$(stringify!($variant)),*].len();
            pub const ALL: [Self; Self::COUNT] = [$(Self::$variant,)*];
            pub const fn stem(self) -> &'static str { match self { $(Self::$variant => $stem,)* } }
            pub const fn extensions(self) -> &'static [&'static str] { match self { $(Self::$variant => &[$($extension),+],)* } }
        }
    };
}

picture_table! {
    SectionPinned, "section-pinned", ["png", "svg"];
    SectionRecent, "section-recent", ["png", "svg"];
    SectionAll, "section-all", ["png", "svg"];
    Folder, "folder", ["svg", "png"];
    Link, "link", ["svg", "png"];
    Pin, "pin", ["png", "svg"];
    SectionOpen, "section-open", ["png", "svg"];
    SectionClosed, "section-closed", ["png", "svg"];
    Tray, "tray", ["png"];
    Spinner, "spinner", ["tgs"];
    StatusWorking, "status-working", ["tgs"];
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Problem {
    Value { section: String, key: String, value: String, reason: String },
    UnknownKey { section: String, key: String },
    UnknownSection { section: String },
    File { file_name: String, reason: String },
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Value { section, key, value, reason } => write!(f, "[{section}] {key}: {value} {reason}"),
            Self::UnknownKey { section, key } if section.is_empty() => write!(f, "{key}: no such key"),
            Self::UnknownKey { section, key } => write!(f, "[{section}] {key}: no such key"),
            Self::UnknownSection { section } => write!(f, "[{section}]: no such section"),
            Self::File { file_name, reason } => write!(f, "{file_name}: {reason}"),
        }
    }
}

pub const ALIASES: &[(&str, &str, &str)] = &[];

pub struct Style {
    name: String,
    id: String,
    dir: Option<PathBuf>,
    base: [Color; Base::COUNT],
    /// Which base colours the file gives (the others are worked out from its roots).
    given: [bool; Base::COUNT],
    roles: [Color; Role::COUNT],
    pictures: [Option<Arc<[u8]>>; Picture::COUNT],
    roundness: f32,
    font_window: Option<String>,
    font_terminal: Option<String>,
}

impl Style {
    pub fn builtin() -> Self {
        Self {
            name: "Default".into(), id: "default".into(), dir: None,
            base: Base::ALL.map(Base::default), given: [false; Base::COUNT], roles: Role::ALL.map(Role::default),
            pictures: std::array::from_fn(|_| None), roundness: 1.0,
            font_window: None, font_terminal: None,
        }
    }

    pub fn from_text(id: &str, text: &str) -> (Self, Vec<Problem>) {
        Self::from_text_with_aliases(id, text, ALIASES)
    }

    fn from_text_with_aliases(id: &str, text: &str, aliases: &[(&str, &str, &str)]) -> (Self, Vec<Problem>) {
        let mut style = Self::builtin();
        style.id = id.into();
        style.name = id.into();
        let mut problems = Vec::new();
        let parsed = match text.parse::<toml::Value>() {
            Ok(toml::Value::Table(table)) => table,
            Ok(_) => {
                problems.push(Problem::File { file_name: "style.toml".into(), reason: "not valid TOML".into() });
                return (style, problems);
            }
            // The parser's own words name the place: the first line of them is enough for the settings page.
            Err(error) => {
                let why = error.message().lines().next().unwrap_or("").trim().to_owned();
                let place = error.span().map(|span| format!(" (line {})", text[..span.start.min(text.len())].lines().count().max(1))).unwrap_or_default();
                problems.push(Problem::File { file_name: "style.toml".into(), reason: format!("not valid TOML{place}: {why}") });
                return (style, problems);
            }
        };
        let mut overrides: [Option<Color>; Role::COUNT] = [None; Role::COUNT];
        let mut given: [Option<Color>; Base::COUNT] = [None; Base::COUNT];
        for (section, value) in parsed {
            if section == "name" {
                if let Some(name) = value.as_str() { style.name = name.into(); }
                else { problems.push(invalid("", "name", &value, "is not a string")); }
                continue;
            }
            if !matches!(section.as_str(), "base" | "colors" | "terminal" | "shape" | "font") {
                if value.is_table() { problems.push(Problem::UnknownSection { section }); }
                else { problems.push(Problem::UnknownKey { section: String::new(), key: section }); }
                continue;
            }
            let Some(table) = value.as_table() else {
                problems.push(invalid(&section, "", &value, "is not a section"));
                continue;
            };
            for (original_key, value) in table {
                let key = aliases.iter().find(|(s, old, _)| *s == section && *old == original_key)
                    .map_or(original_key.as_str(), |(_, _, new)| *new);
                if section == "shape" && key == "roundness" {
                    let number = value.as_float().or_else(|| value.as_integer().map(|v| v as f64));
                    match number {
                        Some(number) if number.is_finite() => style.roundness = number.clamp(0.0, 3.0) as f32,
                        _ => problems.push(invalid(&section, original_key, value, "is not a number")),
                    }
                    continue;
                }
                if section == "font" && matches!(key, "window" | "terminal") {
                    if let Some(font) = value.as_str() {
                        if key == "window" { style.font_window = Some(font.into()); }
                        else { style.font_terminal = Some(font.into()); }
                    } else { problems.push(invalid(&section, original_key, value, "is not a string")); }
                    continue;
                }
                let bases: Vec<Base> = Base::ALL.into_iter().filter(|b| b.section() == section && b.key() == key).collect();
                let roles: Vec<Role> = Role::ALL.into_iter().filter(|r| r.section() == section && r.key() == key).collect();
                if bases.is_empty() && roles.is_empty() {
                    problems.push(Problem::UnknownKey { section: section.clone(), key: original_key.clone() });
                    continue;
                }
                let Some(raw) = value.as_str() else {
                    problems.push(invalid(&section, original_key, value, "is not a colour (#RGB, #RRGGBB or #RRGGBBAA)"));
                    continue;
                };
                let Some(color) = Color::parse(raw) else {
                    problems.push(invalid(&section, original_key, value, "is not a colour (#RGB, #RRGGBB or #RRGGBBAA)"));
                    continue;
                };
                for base in bases { given[base as usize] = Some(color); }
                let explicit_alpha = raw.trim().len() == 9;
                for role in roles {
                    overrides[role as usize] = Some(if explicit_alpha { color } else { color.with_alpha(role.default().a) });
                }
            }
        }
        style.base = resolve_base(&given);
        style.given = given.map(|g| g.is_some());
        for role in Role::ALL {
            style.roles[role as usize] = overrides[role as usize].unwrap_or_else(|| derived(role.default(), role.relation(), &style.base));
        }
        (style, problems)
    }

    pub fn load(dir: &Path) -> (Self, Vec<Problem>) {
        let id = dir.file_name().map_or_else(|| "style".into(), |s| s.to_string_lossy().into_owned());
        let (mut style, mut problems) = match fs::read_to_string(dir.join("style.toml")) {
            Ok(text) => Self::from_text(&id, &text),
            Err(error) => {
                let mut style = Self::builtin();
                style.id = id.clone(); style.name = id;
                (style, vec![Problem::File { file_name: "style.toml".into(), reason: error.to_string() }])
            }
        };
        style.dir = Some(dir.to_path_buf());
        if problems.iter().any(|problem| matches!(problem, Problem::File { file_name, .. } if file_name == "style.toml")) {
            return (style, problems);
        }
        for picture in Picture::ALL {
            for extension in picture.extensions() {
                let file_name = format!("pictures/{}.{}", picture.stem(), extension);
                let path = dir.join(&file_name);
                let metadata = match fs::metadata(&path) {
                    Ok(metadata) => metadata,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                    Err(error) => { problems.push(Problem::File { file_name, reason: error.to_string() }); continue; }
                };
                // Only a regular file is opened: a FIFO or a device would never end (a link to a regular file is fine).
                if !metadata.is_file() {
                    problems.push(Problem::File { file_name, reason: "not a regular file".into() });
                    continue;
                }
                if metadata.len() > 8 * 1024 * 1024 {
                    problems.push(Problem::File { file_name, reason: "larger than 8 MiB".into() });
                    continue;
                }
                match fs::read(&path) {
                    Ok(bytes) if bytes.len() <= 8 * 1024 * 1024 => {
                        style.pictures[picture as usize] = Some(Arc::from(bytes));
                        break;
                    }
                    Ok(_) => problems.push(Problem::File { file_name, reason: "larger than 8 MiB".into() }),
                    Err(error) => problems.push(Problem::File { file_name, reason: error.to_string() }),
                }
            }
        }
        (style, problems)
    }

    pub fn id(&self) -> &str { &self.id }
    pub fn name(&self) -> &str { &self.name }
    pub fn dir(&self) -> Option<&Path> { self.dir.as_deref() }
    pub fn color(&self, role: Role) -> Color { self.roles[role as usize] }
    pub fn base(&self, base: Base) -> Color { self.base[base as usize] }
    /// Whether the file gives this base colour (`false`: it is worked out from the file's roots).
    pub fn base_given(&self, base: Base) -> bool { self.given[base as usize] }
    pub fn picture(&self, picture: Picture) -> Option<Arc<[u8]>> { self.pictures[picture as usize].clone() }
    pub fn roundness(&self) -> f32 { self.roundness }
    pub fn font_window(&self) -> Option<&str> { self.font_window.as_deref() }
    pub fn font_terminal(&self) -> Option<&str> { self.font_terminal.as_deref() }
}

fn invalid(section: &str, key: &str, value: &toml::Value, reason: &str) -> Problem {
    Problem::Value { section: section.into(), key: key.into(), value: value.to_string(), reason: reason.into() }
}

struct ThreadStyle { style: Rc<Style>, generation: u64, was_set: bool }

impl ThreadStyle {
    fn check(&self) {
        if cfg!(debug_assertions) && STRICT.load(Ordering::Relaxed) && !self.was_set {
            panic!("thread {:?} asked for a colour before setting a style", std::thread::current().name().unwrap_or("unnamed"));
        }
    }
}

thread_local! {
    static THREAD_STYLE: RefCell<ThreadStyle> = RefCell::new(ThreadStyle {
        style: Rc::new(Style::builtin()), generation: 0, was_set: false,
    });
}
static STRICT: AtomicBool = AtomicBool::new(false);

pub fn set(style: Style) {
    THREAD_STYLE.with(|cell| {
        let mut state = cell.borrow_mut();
        state.style = Rc::new(style);
        state.generation = state.generation.wrapping_add(1);
        state.was_set = true;
    });
}
pub fn current() -> Rc<Style> { THREAD_STYLE.with(|cell| { let state = cell.borrow(); state.check(); Rc::clone(&state.style) }) }
pub fn generation() -> u64 { THREAD_STYLE.with(|cell| cell.borrow().generation) }
pub fn strict() { STRICT.store(true, Ordering::Relaxed); }

pub struct Listed { pub id: String, pub name: String, pub dir: PathBuf }

pub fn list(styles_dir: &Path) -> Vec<Listed> {
    let Ok(entries) = fs::read_dir(styles_dir) else { return Vec::new(); };
    let mut listed = Vec::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() || !dir.join("style.toml").is_file() { continue; }
        let id = entry.file_name().to_string_lossy().into_owned();
        let name = fs::read_to_string(dir.join("style.toml"))
            .ok().map(|text| Style::from_text(&id, &text).0.name).unwrap_or_else(|| id.clone());
        listed.push(Listed { id, name, dir });
    }
    listed.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
    listed
}

pub fn starter(name: &str) -> String {
    use std::fmt::Write;
    let mut text = String::from("# A Rustam style. Saving this file applies it at once.\n# Remove a colour line to work it out from the base colours.\n# Colours: #RGB, #RRGGBB or #RRGGBBAA.\n");
    let quoted = toml::Value::String(name.into()).to_string();
    let _ = write!(text, "name = {quoted}\n\n[base]\n");
    let mut commented = false;
    for base in Base::ALL.into_iter().filter(|b| b.section() == "base") {
        // Only the three roots are written out: every other colour is worked out from them until the user sets it.
        let root = base.relation() == Relation::Root;
        if !root && !commented {
            text.push_str("# Remove the `#` to set a colour yourself; a commented colour is worked out from background, text and accent.\n");
            commented = true;
        }
        let _ = writeln!(text, "{}{} = \"{}\" # {}", if root { "" } else { "# " }, base.key(), base.default().to_hex(), base.meaning());
    }
    text.push_str("\n[terminal]\n# Remove the `#` to set a colour yourself; a commented colour is worked out from the colours above; on a light ground the terminal takes its light set.\n");
    for role in Role::ALL.into_iter().filter(|r| r.section() == "terminal") {
        let meaning = Base::ALL.into_iter().find(|b| b.section() == "terminal" && b.key() == role.key())
            .map_or(role.meaning(), Base::meaning);
        let _ = writeln!(text, "# {} = \"{}\" # {}", role.key(), role.default().to_hex(), meaning);
    }
    text.push_str("\n[colors]\n");
    for role in Role::ALL.into_iter().filter(|r| r.section() == "colors") {
        let _ = writeln!(text, "# {} = \"{}\" # {}", role.key(), role.default().to_hex(), role.meaning());
    }
    text.push_str("\n[shape]\n# roundness = 1.0 # Multiplies corner radii (0 to 3).\n\n[font]\n# window = \"Inter\"\n# terminal = \"JetBrains Mono 11\"\n\n# Put replacement pictures in pictures/:\n");
    for picture in Picture::ALL {
        let _ = writeln!(text, "# {}.{}", picture.stem(), picture.extensions().join(" or ."));
    }
    text
}

pub fn create(styles_dir: &Path, name: &str) -> io::Result<Listed> {
    fs::create_dir_all(styles_dir)?;
    let mut stem = String::new();
    for ch in name.to_lowercase().chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() { stem.push(ch); }
        else if !stem.ends_with('-') && !stem.is_empty() { stem.push('-'); }
    }
    let stem = stem.trim_end_matches('-');
    let stem = if stem.is_empty() { "style" } else { stem };
    for index in 1_u64.. {
        let id = if index == 1 { stem.to_owned() } else { format!("{stem}-{index}") };
        let dir = styles_dir.join(&id);
        match fs::create_dir(&dir) {
            Ok(()) => {
                fs::create_dir(dir.join("pictures"))?;
                fs::write(dir.join("style.toml"), starter(name))?;
                return Ok(Listed { id, name: name.into(), dir });
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    unreachable!()
}

pub fn write_value(file: &Path, section: &str, key: &str, value: Option<&str>) -> io::Result<()> {
    let text = fs::read_to_string(file)?;
    let mut document = text.parse::<toml_edit::DocumentMut>()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if let Some(value) = value {
        let mut parsed = value.parse::<toml_edit::Value>().unwrap_or_else(|_| toml_edit::Value::from(value));
        if document.get(section).is_none() { document[section] = toml_edit::Item::Table(toml_edit::Table::new()); }
        let table = document[section].as_table_mut().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "section is not a table"))?;
        // The line keeps what stood around the old value: the comment at its end says what the colour is for.
        if let Some(old) = table.get(key).and_then(toml_edit::Item::as_value) { *parsed.decor_mut() = old.decor().clone(); }
        table[key] = toml_edit::Item::Value(parsed);
    } else if document.get(section).and_then(toml_edit::Item::as_table).is_some() {
        let next_section = document.iter().map(|(name, _)| name.to_owned())
            .skip_while(|name| name != section).nth(1);
        let table = document.get_mut(section).and_then(toml_edit::Item::as_table_mut).expect("section was checked");
        let keys: Vec<String> = table.iter().map(|(name, _)| name.to_owned()).collect();
        let next_key = keys.iter().position(|name| name == key).and_then(|i| keys.get(i + 1)).cloned();
        if let Some((removed_key, _)) = table.remove_entry(key) {
            let prefix = removed_key.leaf_decor().prefix().and_then(toml_edit::RawString::as_str).unwrap_or("");
            if prefix.contains('#') {
                if let Some(next_key) = next_key {
                    if let Some(mut next) = table.key_mut(&next_key) {
                        let combined = format!("{prefix}{}", next.leaf_decor().prefix().and_then(toml_edit::RawString::as_str).unwrap_or(""));
                        next.leaf_decor_mut().set_prefix(combined);
                    }
                } else if let Some(next_section) = next_section {
                    if let Some(next) = document.get_mut(&next_section).and_then(toml_edit::Item::as_table_mut) {
                        let combined = format!("{prefix}{}", next.decor().prefix().and_then(toml_edit::RawString::as_str).unwrap_or(""));
                        next.decor_mut().set_prefix(combined);
                    }
                } else {
                    document.set_trailing(format!("{prefix}{}", document.trailing().as_str().unwrap_or("")));
                }
            }
        }
    }
    // The new text takes the file's place in one step, so whoever watches the file never reads half of it.
    let mut temp = file.as_os_str().to_owned();
    temp.push(".new");
    let temp = PathBuf::from(temp);
    fs::write(&temp, document.to_string())?;
    fs::rename(&temp, file)
}

#[cfg(test)]
mod tests;
