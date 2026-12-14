//! Persian/Arabic shaping and a small bidirectional reordering pass.
//!
//! The renderer in `ui.rs` draws glyphs one by one with `ab_glyph`, which does
//! not apply Arabic contextual forms or the Unicode bidi algorithm. PotMPV
//! gets this from Uniscribe/DirectWrite; on Linux the clean equivalent is a
//! shaping engine, but pulling in HarfBuzz for two labels would be a large
//! dependency for this UI-only milestone. The system Vazirmatn font ships the
//! Arabic Presentation Forms-B block, so this module maps each letter to its
//! isolated/final/initial/medial form and reorders runs for right-to-left
//! display. It covers Persian, Arabic, Hebrew and mixed file names, including
//! lam-alef ligatures and Latin/digit runs inside RTL text.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    Rtl,
    Ltr,
    Neutral,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Joining {
    /// Connects to both sides (ب, پ, م, ...).
    Dual,
    /// Connects only to the previous letter (ا, د, ر, و, ...).
    Right,
    /// Does not join (hamza, punctuation, spaces, marks).
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Form {
    Isolated,
    Final,
    Initial,
    Medial,
}

#[derive(Debug, Clone, Copy)]
struct Unit {
    ch: char,
    /// Presentation form chosen for an Arabic letter, or `ch` itself.
    glyph: char,
    joining: Joining,
    dir: Direction,
    /// Combining marks stay in the same visual cluster as their base letter.
    marks: [char; 4],
    mark_len: usize,
    /// Lam-alef is already a single glyph and cannot join to the next letter.
    ligature: bool,
    /// Alef variant for a lam-alef ligature (1 = madda, 2 = hamza above,
    /// 3 = hamza below, 4 = plain alef).
    ligature_variant: u8,
}

impl Unit {
    fn plain(ch: char, dir: Direction) -> Self {
        Self {
            ch,
            glyph: ch,
            joining: Joining::None,
            dir,
            marks: ['\0'; 4],
            mark_len: 0,
            ligature: false,
            ligature_variant: 0,
        }
    }

    fn push_mark(&mut self, mark: char) {
        if self.mark_len < self.marks.len() {
            self.marks[self.mark_len] = mark;
            self.mark_len += 1;
        }
    }
}

/// Convert logical text to the visual glyph order used by a left-to-right
/// glyph renderer. Plain Latin text is returned unchanged.
pub fn visual_text(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut dirs: Vec<Direction> = chars
        .iter()
        .map(|&c| {
            if is_mark(c) {
                Direction::Neutral
            } else {
                char_direction(c)
            }
        })
        .collect();
    resolve_neutrals(&chars, &mut dirs);

    let mut units: Vec<Unit> = Vec::with_capacity(chars.len());
    for (i, &ch) in chars.iter().enumerate() {
        if is_mark(ch) {
            if let Some(last) = units.last_mut() {
                last.push_mark(ch);
            } else {
                units.push(Unit::plain(ch, Direction::Ltr));
            }
            continue;
        }
        let mut unit = Unit::plain(ch, dirs[i]);
        if let Some(joining) = joining(ch) {
            unit.joining = joining;
        }
        units.push(unit);
    }

    // Lam + alef is a mandatory ligature in Persian and Arabic. Do it before
    // context selection so the preceding letter joins to the ligature and the
    // following letter sees the alef's right-joining boundary.
    ligate_lam_alef(&mut units);

    // Assign contextual forms. Spaces and punctuation have Joining::None, so
    // they naturally break a join.
    for i in 0..units.len() {
        let prev = i.checked_sub(1).and_then(|p| units.get(p));
        let next = units.get(i + 1);
        let current = units[i];
        if units[i].ligature {
            let final_form = prev.map_or(false, |p| p.joining == Joining::Dual);
            units[i].glyph = lam_alef_glyph(units[i].ligature_variant, final_form);
            units[i].joining = Joining::Right;
            continue;
        }
        let Some(join_type) = joining(current.ch) else {
            continue;
        };
        let join_prev = prev.map_or(false, |p| p.joining == Joining::Dual);
        let join_next = join_type == Joining::Dual
            && next.map_or(false, |n| {
                n.dir == Direction::Rtl && joining(n.ch).is_some()
            });
        let form = match (join_prev, join_next) {
            (false, false) => Form::Isolated,
            (true, false) => Form::Final,
            (false, true) => Form::Initial,
            (true, true) => Form::Medial,
        };
        units[i].glyph = presentation_form(current.ch, form).unwrap_or(current.ch);
    }

    // Keep digits and Latin words together inside an RTL paragraph. The
    // direction pass already gives them Ltr runs; this also groups a digit
    // sequence so reversing the run does not turn 123 into 321.
    let runs = split_runs(&units);
    let base = paragraph_direction(&chars, &dirs);
    let mut out = String::with_capacity(text.len() + 8);
    if base == Direction::Rtl {
        for run in runs.iter().rev() {
            emit_run(&mut out, run);
        }
    } else {
        for run in runs {
            emit_run(&mut out, &run);
        }
    }
    out
}

fn emit_run(out: &mut String, run: &[Unit]) {
    if run.first().map_or(false, |u| u.dir == Direction::Rtl) {
        for unit in run.iter().rev() {
            out.push(unit.glyph);
            for &mark in &unit.marks[..unit.mark_len] {
                out.push(mark);
            }
        }
    } else {
        for unit in run {
            out.push(unit.glyph);
            for &mark in &unit.marks[..unit.mark_len] {
                out.push(mark);
            }
        }
    }
}

fn split_runs(units: &[Unit]) -> Vec<&[Unit]> {
    let mut runs = Vec::new();
    let mut start = 0usize;
    for i in 1..=units.len() {
        if i == units.len() || units[i].dir != units[start].dir {
            runs.push(&units[start..i]);
            start = i;
        }
    }
    runs
}

fn resolve_neutrals(chars: &[char], dirs: &mut [Direction]) {
    let base = paragraph_direction(chars, dirs);
    let mut i = 0usize;
    while i < dirs.len() {
        if dirs[i] != Direction::Neutral || is_mark(chars[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < dirs.len() && dirs[i] == Direction::Neutral && !is_mark(chars[i]) {
            i += 1;
        }
        let prev = start
            .checked_sub(1)
            .map(|p| dirs[p])
            .filter(|d| *d != Direction::Neutral)
            .unwrap_or(base);
        let next = dirs
            .get(i)
            .copied()
            .filter(|d| *d != Direction::Neutral)
            .unwrap_or(base);
        let resolved = if prev == next { prev } else { base };
        for dir in &mut dirs[start..i] {
            *dir = resolved;
        }
    }
}

fn paragraph_direction(chars: &[char], dirs: &[Direction]) -> Direction {
    for (i, &c) in chars.iter().enumerate() {
        if is_rtl_char(c) {
            return Direction::Rtl;
        }
        if is_ltr_char(c) && dirs[i] != Direction::Neutral {
            return Direction::Ltr;
        }
    }
    Direction::Ltr
}

fn char_direction(c: char) -> Direction {
    if c.is_ascii_digit()
        || ('\u{0660}'..='\u{0669}').contains(&c)
        || ('\u{06F0}'..='\u{06F9}').contains(&c)
    {
        Direction::Ltr
    } else if is_rtl_char(c) {
        Direction::Rtl
    } else if is_ltr_char(c) {
        Direction::Ltr
    } else {
        Direction::Neutral
    }
}

fn is_rtl_char(c: char) -> bool {
    matches!(c,
        '\u{0590}'..='\u{05FF}'
        | '\u{0600}'..='\u{06FF}'
        | '\u{0750}'..='\u{077F}'
        | '\u{08A0}'..='\u{08FF}'
        | '\u{FB50}'..='\u{FDFF}'
        | '\u{FE70}'..='\u{FEFF}'
    )
}

fn is_ltr_char(c: char) -> bool {
    (c.is_alphabetic() && !is_rtl_char(c)) || ('\u{00C0}'..='\u{024F}').contains(&c)
}

fn is_mark(c: char) -> bool {
    matches!(c,
        '\u{0610}'..='\u{061A}'
        | '\u{064B}'..='\u{065F}'
        | '\u{0670}'
        | '\u{06D6}'..='\u{06ED}'
        | '\u{0300}'..='\u{036F}'
    )
}

fn lam_alef_glyph(variant: u8, final_form: bool) -> char {
    match (variant, final_form) {
        (1, false) => '\u{FEF5}',
        (1, true) => '\u{FEF6}',
        (2, false) => '\u{FEF7}',
        (2, true) => '\u{FEF8}',
        (3, false) => '\u{FEF9}',
        (3, true) => '\u{FEFA}',
        (_, false) => '\u{FEFB}',
        (_, true) => '\u{FEFC}',
    }
}

fn ligate_lam_alef(units: &mut Vec<Unit>) {
    let mut i = 0usize;
    while i + 1 < units.len() {
        if units[i].ch != '\u{0644}' {
            i += 1;
            continue;
        }
        let next = units[i + 1].ch;
        let variant = match next {
            '\u{0622}' => 1u32,
            '\u{0623}' => 2,
            '\u{0625}' => 3,
            '\u{0627}' => 4,
            _ => {
                i += 1;
                continue;
            }
        };
        // Keep the alef's combining marks with the ligature.
        let alef_marks = units[i + 1].marks;
        let alef_mark_len = units[i + 1].mark_len;
        units[i].ligature = true;
        units[i].ligature_variant = variant as u8;
        // Keep `ch` as lam so the preceding letter still sees a dual-joining
        // neighbour and takes its initial/medial form. The ligature itself is
        // right-joining, which is fixed in the form pass.
        units[i].glyph = lam_alef_glyph(variant as u8, false);
        for j in 0..alef_mark_len {
            units[i].push_mark(alef_marks[j]);
        }
        units.remove(i + 1);
        i += 1;
    }
}

fn joining(c: char) -> Option<Joining> {
    match c {
        '\u{0621}' => Some(Joining::None),
        '\u{0622}' | '\u{0623}' | '\u{0624}' | '\u{0625}' | '\u{0627}' | '\u{0629}'
        | '\u{062F}' | '\u{0630}' | '\u{0631}' | '\u{0632}' | '\u{0648}' | '\u{0649}'
        | '\u{0671}' | '\u{0672}' | '\u{0673}' | '\u{0675}' | '\u{0676}' | '\u{0677}'
        | '\u{0688}' | '\u{0689}' | '\u{068A}' | '\u{068B}' | '\u{068C}' | '\u{068D}'
        | '\u{068E}' | '\u{068F}' | '\u{0690}' | '\u{0691}' | '\u{0692}' | '\u{0693}'
        | '\u{0694}' | '\u{0695}' | '\u{0696}' | '\u{0697}' | '\u{0698}' | '\u{0699}'
        | '\u{06C0}' | '\u{06C3}' | '\u{06C4}' | '\u{06C5}' | '\u{06C6}' | '\u{06C7}'
        | '\u{06C8}' | '\u{06C9}' | '\u{06CA}' | '\u{06CB}' | '\u{06CD}' | '\u{06CF}'
        | '\u{06D2}' | '\u{06D3}' | '\u{06D5}' | '\u{06EE}' | '\u{06EF}' => Some(Joining::Right),
        '\u{0626}'
        | '\u{0628}'
        | '\u{062A}'..='\u{062E}'
        | '\u{0633}'..='\u{063A}'
        | '\u{0640}'..='\u{0647}'
        | '\u{064A}'
        | '\u{066E}'
        | '\u{066F}'
        | '\u{0678}'..='\u{0687}'
        | '\u{069A}'..='\u{06BF}'
        | '\u{06C1}'
        | '\u{06C2}'
        | '\u{06CC}'
        | '\u{06CE}'
        | '\u{06D0}'
        | '\u{06D1}'
        | '\u{06FA}'..='\u{06FC}'
        | '\u{06FF}' => Some(Joining::Dual),
        _ => None,
    }
}

fn presentation_form(c: char, form: Form) -> Option<char> {
    let (isolated, final_, initial, medial) = forms(c)?;
    let pick = match form {
        Form::Isolated => isolated,
        Form::Final => final_,
        Form::Initial => initial,
        Form::Medial => medial,
    };
    pick.filter(|&p| p != '\0').or(isolated)
}

fn forms(c: char) -> Option<(Option<char>, Option<char>, Option<char>, Option<char>)> {
    let f = |a: u32, b: u32, c: u32, d: u32| {
        (
            char::from_u32(a),
            char::from_u32(b),
            char::from_u32(c),
            char::from_u32(d),
        )
    };
    Some(match c {
        '\u{0621}' => f(0xFE80, 0, 0, 0),
        '\u{0622}' => f(0xFE81, 0xFE82, 0, 0),
        '\u{0623}' => f(0xFE83, 0xFE84, 0, 0),
        '\u{0624}' => f(0xFE85, 0xFE86, 0, 0),
        '\u{0625}' => f(0xFE87, 0xFE88, 0, 0),
        '\u{0626}' => f(0xFE89, 0xFE8A, 0xFE8B, 0xFE8C),
        '\u{0627}' => f(0xFE8D, 0xFE8E, 0, 0),
        '\u{0628}' => f(0xFE8F, 0xFE90, 0xFE91, 0xFE92),
        '\u{0629}' => f(0xFE93, 0xFE94, 0, 0),
        '\u{062A}' => f(0xFE95, 0xFE96, 0xFE97, 0xFE98),
        '\u{062B}' => f(0xFE99, 0xFE9A, 0xFE9B, 0xFE9C),
        '\u{062C}' => f(0xFE9D, 0xFE9E, 0xFE9F, 0xFEA0),
        '\u{062D}' => f(0xFEA1, 0xFEA2, 0xFEA3, 0xFEA4),
        '\u{062E}' => f(0xFEA5, 0xFEA6, 0xFEA7, 0xFEA8),
        '\u{062F}' => f(0xFEA9, 0xFEAA, 0, 0),
        '\u{0630}' => f(0xFEAB, 0xFEAC, 0, 0),
        '\u{0631}' => f(0xFEAD, 0xFEAE, 0, 0),
        '\u{0632}' => f(0xFEAF, 0xFEB0, 0, 0),
        '\u{0633}' => f(0xFEB1, 0xFEB2, 0xFEB3, 0xFEB4),
        '\u{0634}' => f(0xFEB5, 0xFEB6, 0xFEB7, 0xFEB8),
        '\u{0635}' => f(0xFEB9, 0xFEBA, 0xFEBB, 0xFEBC),
        '\u{0636}' => f(0xFEBD, 0xFEBE, 0xFEBF, 0xFEC0),
        '\u{0637}' => f(0xFEC1, 0xFEC2, 0xFEC3, 0xFEC4),
        '\u{0638}' => f(0xFEC5, 0xFEC6, 0xFEC7, 0xFEC8),
        '\u{0639}' => f(0xFEC9, 0xFECA, 0xFECB, 0xFECC),
        '\u{063A}' => f(0xFECD, 0xFECE, 0xFECF, 0xFED0),
        '\u{0641}' => f(0xFED1, 0xFED2, 0xFED3, 0xFED4),
        '\u{0642}' => f(0xFED5, 0xFED6, 0xFED7, 0xFED8),
        '\u{0643}' => f(0xFED9, 0xFEDA, 0xFEDB, 0xFEDC),
        '\u{0644}' => f(0xFEDD, 0xFEDE, 0xFEDF, 0xFEE0),
        '\u{0645}' => f(0xFEE1, 0xFEE2, 0xFEE3, 0xFEE4),
        '\u{0646}' => f(0xFEE5, 0xFEE6, 0xFEE7, 0xFEE8),
        '\u{0647}' => f(0xFEE9, 0xFEEA, 0xFEEB, 0xFEEC),
        '\u{0648}' => f(0xFEED, 0xFEEE, 0, 0),
        '\u{0649}' => f(0xFEEF, 0xFEF0, 0, 0),
        '\u{064A}' => f(0xFEF1, 0xFEF2, 0xFEF3, 0xFEF4),
        '\u{067E}' => f(0xFB56, 0xFB57, 0xFB58, 0xFB59),
        '\u{0686}' => f(0xFB7A, 0xFB7B, 0xFB7C, 0xFB7D),
        '\u{0698}' => f(0xFB8A, 0xFB8B, 0, 0),
        '\u{06A9}' => f(0xFB8E, 0xFB8F, 0xFB90, 0xFB91),
        '\u{06AF}' => f(0xFB92, 0xFB93, 0xFB94, 0xFB95),
        '\u{06C0}' => f(0xFBA4, 0xFBA5, 0, 0),
        '\u{06C1}' => f(0xFBA6, 0xFBA7, 0xFBA8, 0xFBA9),
        '\u{06CC}' => f(0xFBFC, 0xFBFD, 0xFBFE, 0xFBFF),
        '\u{06D5}' => f(0xFBAE, 0xFBAF, 0, 0),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latin_text_is_untouched() {
        assert_eq!(
            visual_text("This is how you grow _-.mp4"),
            "This is how you grow _-.mp4"
        );
        assert_eq!(visual_text("movie 123"), "movie 123");
    }

    #[test]
    fn persian_letters_use_contextual_forms_and_rtl_order() {
        // س ل ا م: seen initial, lam-alef final ligature, meem isolated.
        assert_eq!(
            visual_text("\u{0633}\u{0644}\u{0627}\u{0645}"),
            "\u{FEE1}\u{FEFC}\u{FEB3}"
        );
    }

    #[test]
    fn persian_words_keep_their_letter_forms() {
        // پدر: peh initial, dal final, reh isolated.
        assert_eq!(
            visual_text("\u{067E}\u{062F}\u{0631}"),
            "\u{FEAD}\u{FEAA}\u{FB58}"
        );
    }

    #[test]
    fn digits_inside_rtl_keep_left_to_right_order() {
        let out = visual_text("قسمت 123");
        assert!(
            out.starts_with("123 "),
            "digits must not be reversed: {out:?}"
        );
        assert!(out.contains('\u{FEE4}')); // meem medial in "قسمت"
    }

    #[test]
    fn lam_alef_ligature_is_one_glyph() {
        let out = visual_text("\u{0644}\u{0627}");
        assert_eq!(out.chars().count(), 1);
        assert_eq!(out, "\u{FEFB}");
    }

    #[test]
    fn mixed_persian_filename_has_sane_order() {
        let out = visual_text("قسمت 01 - آغاز.mp4");
        assert!(
            out.starts_with("mp4."),
            "extension should be on the left: {out:?}"
        );
        assert!(out.contains("01 "), "number keeps its order: {out:?}");
        assert!(
            !out.contains('\u{0642}'),
            "raw Persian letters must be shaped"
        );
    }

    #[test]
    fn marks_stay_with_their_letter() {
        let out = visual_text("\u{0645}\u{064E}\u{0631}");
        assert_eq!(out.chars().count(), 3);
        assert_eq!(out.chars().next(), Some('\u{FEAE}'));
        assert!(out.contains('\u{064E}'));
    }
}
