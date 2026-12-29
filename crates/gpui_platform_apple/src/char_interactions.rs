use std::ops::Deref;

use skrifa::raw::{
    FontRead, ReadError,
    tables::{
        gdef::Gdef,
        gpos::{
            CursivePos, Gpos, MarkBasePos, MarkLigPos, MarkMarkPos, PairPos, PositionSubtables,
            ValueRecord,
        },
        gsub::{
            AlternateSubst, Gsub, LigatureSubst, MultipleSubst, ReverseChainSingleSubst,
            SingleSubst, SubstitutionSubtables,
        },
        kern::{Kern, SubtableKind},
        layout::{ChainedSequenceContext, ClassDef, CoverageTable, LookupFlag, SequenceContext},
    },
    types::{BigEndian, GlyphId16},
};

/// How two neighboring characters affect each other's shaping.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CharInteraction {
    /// Each is shaped as if the other weren't there.
    None,
    /// The second changes only the position and advance of the first, as in most kerning.
    Kerned,
    /// They must be shaped together, as when they form a ligature.
    Joined,
}

/// Which pairs of printable ASCII characters a font can shape differently together than apart.
///
/// This tells where a line can be cut into pieces that other lines can reuse. An OpenType rule
/// matches consecutive glyphs, so if none matches `a` directly before `b`, none reaches across that
/// pair, and the text on either side shapes the same without the other. Few pairs interact: a
/// typical coding font joins about 1 in 60.
///
/// Rules count even if their feature is off. What a text system does beyond the font's rules isn't
/// covered, such as replacing a letter and a combining mark with one glyph. So lines with marks,
/// joiners or scripts other than Latin must be shaped whole.
pub(crate) struct CharInteractions {
    /// Indexed by the first character of a pair.
    joined: [CharSet; ASCII_LEN],
    kerned: [CharSet; ASCII_LEN],
}

/// A part of a line that isn't joined to the text around it.
pub(crate) struct TextPiece<'a> {
    /// The text that can affect its glyphs: its own, and the next piece's if the two are kerned.
    pub(crate) text: &'a str,
    /// The length of its own text, in bytes.
    pub(crate) len: usize,
}

/// A bit for each ASCII character.
type CharSet = u128;

const ASCII_LEN: usize = 128;
/// Stands for all non-ASCII characters.
const OTHER: u8 = 0x7f;

/// A font's layout tables are malformed, or have rules this analysis doesn't cover.
struct Unsupported;

impl From<ReadError> for Unsupported {
    fn from(_: ReadError) -> Self {
        Self
    }
}

type Result<T, E = Unsupported> = std::result::Result<T, E>;

impl CharInteractions {
    /// Reads a font's layout tables. `glyph_for_char` looks up the glyph of a character, and
    /// `table` the table with a tag. Both return `None` if the font has none.
    ///
    /// Returns `None` for fonts this can't analyze, such as those that use Apple's `morx` table
    /// instead of OpenType rules.
    pub(crate) fn from_tables<T: Deref<Target = [u8]>>(
        glyph_for_char: impl Fn(char) -> Option<u32>,
        mut table: impl FnMut([u8; 4]) -> Option<T>,
    ) -> Option<Self> {
        if [*b"morx", *b"mort", *b"kerx"]
            .into_iter()
            .any(|tag| table(tag).is_some())
        {
            return None;
        }
        let [gsub, gpos, gdef, kern] = [*b"GSUB", *b"GPOS", *b"GDEF", *b"kern"].map(&mut table);
        let mut rules = Rules::new(glyph_for_char);
        rules
            .read(
                gsub.as_deref(),
                gpos.as_deref(),
                gdef.as_deref(),
                kern.as_deref(),
            )
            .ok()?;
        Some(rules.interactions)
    }

    /// Cuts `line` between any two characters that aren't joined.
    pub(crate) fn pieces<'a>(&'a self, line: &'a str) -> impl Iterator<Item = TextPiece<'a>> {
        let mut start = 0;
        let (mut end, mut kerned) = self.piece_end(line, start);
        std::iter::from_fn(move || {
            if start == line.len() {
                return None;
            }
            let (next_end, next_kerned) = self.piece_end(line, end);
            let piece = TextPiece {
                text: &line[start..if kerned { next_end } else { end }],
                len: end - start,
            };
            (start, end, kerned) = (end, next_end, next_kerned);
            Some(piece)
        })
    }

    /// Returns where the piece starting at `start` ends, and whether it's kerned with the next one.
    fn piece_end(&self, line: &str, start: usize) -> (usize, bool) {
        let bytes = line.as_bytes();
        // Non-ASCII bytes are joined to each other, so this never cuts inside a character.
        for end in start + 1..bytes.len() {
            match self.between(bytes[end - 1], bytes[end]) {
                CharInteraction::None => return (end, false),
                CharInteraction::Kerned => return (end, true),
                CharInteraction::Joined => {}
            }
        }
        (bytes.len(), false)
    }

    /// How `first` interacts with a `second` right after it. Bytes other than printable ASCII are
    /// joined to everything.
    fn between(&self, first: u8, second: u8) -> CharInteraction {
        let first = usize::from(first.min(OTHER));
        let second = char_set(second.min(OTHER));
        if self.joined[first] & second != 0 {
            CharInteraction::Joined
        } else if self.kerned[first] & second != 0 {
            CharInteraction::Kerned
        } else {
            CharInteraction::None
        }
    }

    /// Joins all neighbors in a rule, given the characters that can stand at each of its positions.
    fn join(&mut self, positions: impl IntoIterator<Item = CharSet>) {
        let mut previous = 0;
        for position in positions {
            for character in chars_in(previous) {
                self.joined[character] |= position;
            }
            previous = position;
        }
    }

    fn join_to_everything(&mut self, characters: CharSet) {
        for character in chars_in(characters) {
            self.joined[character] = CharSet::MAX;
        }
        for followers in &mut self.joined {
            *followers |= characters;
        }
    }
}

fn char_set(character: u8) -> CharSet {
    1 << character
}

fn chars_in(mut set: CharSet) -> impl Iterator<Item = usize> {
    std::iter::from_fn(move || {
        let next = (set != 0).then(|| set.trailing_zeros() as usize)?;
        set &= set - 1;
        Some(next)
    })
}

struct Rules {
    /// The characters each glyph can come from, by glyph id.
    sources: Vec<CharSet>,
    /// The glyphs with at least one source.
    glyphs: Vec<u16>,
    interactions: CharInteractions,
}

impl Rules {
    fn new(glyph_for_char: impl Fn(char) -> Option<u32>) -> Self {
        let mut this = Self {
            sources: vec![0; usize::from(u16::MAX) + 1],
            glyphs: Vec::new(),
            interactions: CharInteractions {
                joined: [0; ASCII_LEN],
                kerned: [0; ASCII_LEN],
            },
        };
        for character in 0..=OTHER {
            let glyph = matches!(character, b' '..=b'~')
                .then(|| glyph_for_char(character.into()))
                .flatten()
                .and_then(|glyph| u16::try_from(glyph).ok());
            match glyph {
                Some(glyph) => this.sources[usize::from(glyph)] |= char_set(character),
                // Not analyzed, or drawn in a fallback font, which can depend on the neighbors.
                None => this.interactions.join_to_everything(char_set(character)),
            }
        }
        this
    }

    fn read(
        &mut self,
        gsub: Option<&[u8]>,
        gpos: Option<&[u8]>,
        gdef: Option<&[u8]>,
        kern: Option<&[u8]>,
    ) -> Result<()> {
        let gsub = gsub.map(|data| Gsub::read(data.into())).transpose()?;
        if let Some(gsub) = &gsub {
            self.follow_substitutions(gsub)?;
        }
        self.glyphs = (0..=u16::MAX)
            .filter(|&glyph| self.sources_of(glyph) != 0)
            .collect();
        if let Some(gdef) = gdef {
            self.read_marks(&Gdef::read(gdef.into())?)?;
        }
        if let Some(gsub) = &gsub {
            self.read_gsub(gsub)?;
        }
        if let Some(gpos) = gpos {
            self.read_gpos(&Gpos::read(gpos.into())?)?;
        }
        if let Some(kern) = kern {
            self.read_kern(&Kern::read(kern.into())?)?;
        }
        Ok(())
    }

    /// Finds the glyphs that substitutions can turn each character into. A ligature comes from
    /// every glyph it replaces.
    fn follow_substitutions(&mut self, gsub: &Gsub) -> Result<()> {
        let mut substitutions = Vec::new();
        for lookup in gsub.lookup_list()?.lookups().iter() {
            match lookup?.subtables()? {
                SubstitutionSubtables::Single(tables) => {
                    for table in tables.iter() {
                        match table? {
                            SingleSubst::Format1(table) => {
                                let delta = table.delta_glyph_id();
                                substitutions.extend(
                                    glyphs_in(&table.coverage()?)
                                        .map(|glyph| (glyph, glyph.wrapping_add_signed(delta))),
                                );
                            }
                            SingleSubst::Format2(table) => substitutions.extend(
                                glyphs_in(&table.coverage()?)
                                    .zip(ids(table.substitute_glyph_ids())),
                            ),
                            SingleSubst::Format3(_) | SingleSubst::Format4(_) => {
                                return Err(Unsupported);
                            }
                        }
                    }
                }
                SubstitutionSubtables::Multiple(tables) => {
                    for table in tables.iter() {
                        let MultipleSubst::Format1(table) = table? else {
                            return Err(Unsupported);
                        };
                        for (glyph, sequence) in
                            glyphs_in(&table.coverage()?).zip(table.sequences().iter())
                        {
                            substitutions.extend(
                                ids(sequence?.substitute_glyph_ids())
                                    .map(|substitute| (glyph, substitute)),
                            );
                        }
                    }
                }
                SubstitutionSubtables::Alternate(tables) => {
                    for table in tables.iter() {
                        let AlternateSubst::Format1(table) = table? else {
                            return Err(Unsupported);
                        };
                        for (glyph, alternates) in
                            glyphs_in(&table.coverage()?).zip(table.alternate_sets().iter())
                        {
                            substitutions.extend(
                                ids(alternates?.alternate_glyph_ids())
                                    .map(|alternate| (glyph, alternate)),
                            );
                        }
                    }
                }
                SubstitutionSubtables::Ligature(tables) => {
                    for table in tables.iter() {
                        let LigatureSubst::Format1(table) = table? else {
                            return Err(Unsupported);
                        };
                        for (glyph, ligatures) in
                            glyphs_in(&table.coverage()?).zip(table.ligature_sets().iter())
                        {
                            for ligature in ligatures?.ligatures().iter() {
                                let ligature = ligature?;
                                let replacement = ligature.ligature_glyph().to_u16();
                                substitutions.push((glyph, replacement));
                                substitutions.extend(
                                    ids(ligature.component_glyph_ids())
                                        .map(|component| (component, replacement)),
                                );
                            }
                        }
                    }
                }
                SubstitutionSubtables::Reverse(tables) => {
                    for table in tables.iter() {
                        let ReverseChainSingleSubst::Format1(table) = table? else {
                            return Err(Unsupported);
                        };
                        substitutions.extend(
                            glyphs_in(&table.coverage()?).zip(ids(table.substitute_glyph_ids())),
                        );
                    }
                }
                // These only apply other lookups, which the loop also reads.
                SubstitutionSubtables::Contextual(_)
                | SubstitutionSubtables::ChainContextual(_)
                | SubstitutionSubtables::EmptyExtension => {}
            }
        }
        let mut changed = true;
        while changed {
            changed = false;
            for &(glyph, substitute) in &substitutions {
                let new = self.sources_of(glyph) & !self.sources_of(substitute);
                self.sources[usize::from(substitute)] |= new;
                changed |= new != 0;
            }
        }
        Ok(())
    }

    /// Joins characters that can become marks to everything, since rules can skip over marks.
    fn read_marks(&mut self, gdef: &Gdef) -> Result<()> {
        const MARK: u32 = 3;
        if let Some(classes) = gdef.glyph_class_def().transpose()? {
            let marks = self
                .glyphs
                .iter()
                .filter(|&&glyph| classes.get(GlyphId16::new(glyph)) == MARK)
                .fold(0, |marks, &glyph| marks | self.sources_of(glyph));
            self.interactions.join_to_everything(marks);
        }
        Ok(())
    }

    fn read_gsub(&mut self, gsub: &Gsub) -> Result<()> {
        for lookup in gsub.lookup_list()?.lookups().iter() {
            let lookup = lookup?;
            let flag = lookup.lookup_flag();
            match lookup.subtables()? {
                // These replace a glyph regardless of its neighbors.
                SubstitutionSubtables::Single(_)
                | SubstitutionSubtables::Alternate(_)
                | SubstitutionSubtables::EmptyExtension => {}
                SubstitutionSubtables::Multiple(tables) => {
                    for table in tables.iter() {
                        let MultipleSubst::Format1(table) = table? else {
                            return Err(Unsupported);
                        };
                        for (glyph, sequence) in
                            glyphs_in(&table.coverage()?).zip(table.sequences().iter())
                        {
                            // Deleting a glyph makes the ones around it neighbors.
                            if sequence?.substitute_glyph_ids().is_empty() {
                                self.interactions.join_to_everything(self.sources_of(glyph));
                            }
                        }
                    }
                }
                _ if skips_letters(flag) => return Err(Unsupported),
                SubstitutionSubtables::Ligature(tables) => {
                    for table in tables.iter() {
                        let LigatureSubst::Format1(table) = table? else {
                            return Err(Unsupported);
                        };
                        for (glyph, ligatures) in
                            glyphs_in(&table.coverage()?).zip(table.ligature_sets().iter())
                        {
                            for ligature in ligatures?.ligatures().iter() {
                                let glyphs = [glyph]
                                    .into_iter()
                                    .chain(ids(ligature?.component_glyph_ids()));
                                self.join_glyphs(glyphs);
                            }
                        }
                    }
                }
                SubstitutionSubtables::Contextual(tables) => {
                    for table in tables.iter() {
                        self.read_context(&table?)?;
                    }
                }
                SubstitutionSubtables::ChainContextual(tables) => {
                    for table in tables.iter() {
                        self.read_chained_context(&table?)?;
                    }
                }
                SubstitutionSubtables::Reverse(tables) => {
                    for table in tables.iter() {
                        let ReverseChainSingleSubst::Format1(table) = table? else {
                            return Err(Unsupported);
                        };
                        let mut positions = Vec::new();
                        for coverage in table.backtrack_coverages().iter() {
                            positions.push(self.sources_in(&coverage?));
                        }
                        positions.reverse();
                        positions.push(self.sources_in(&table.coverage()?));
                        for coverage in table.lookahead_coverages().iter() {
                            positions.push(self.sources_in(&coverage?));
                        }
                        self.interactions.join(positions);
                    }
                }
            }
        }
        Ok(())
    }

    fn read_gpos(&mut self, gpos: &Gpos) -> Result<()> {
        for lookup in gpos.lookup_list()?.lookups().iter() {
            let lookup = lookup?;
            let flag = lookup.lookup_flag();
            match lookup.subtables()? {
                // This moves a glyph regardless of its neighbors.
                PositionSubtables::Single(_) | PositionSubtables::EmptyExtension => {}
                PositionSubtables::MarkToBase(tables) => {
                    for table in tables.iter() {
                        let MarkBasePos::Format1(table) = table? else {
                            return Err(Unsupported);
                        };
                        self.interactions
                            .join_to_everything(self.sources_in(&table.mark_coverage()?));
                    }
                }
                PositionSubtables::MarkToLig(tables) => {
                    for table in tables.iter() {
                        let MarkLigPos::Format1(table) = table? else {
                            return Err(Unsupported);
                        };
                        self.interactions
                            .join_to_everything(self.sources_in(&table.mark_coverage()?));
                    }
                }
                PositionSubtables::MarkToMark(tables) => {
                    for table in tables.iter() {
                        let MarkMarkPos::Format1(table) = table? else {
                            return Err(Unsupported);
                        };
                        self.interactions
                            .join_to_everything(self.sources_in(&table.mark1_coverage()?));
                    }
                }
                _ if skips_letters(flag) => return Err(Unsupported),
                PositionSubtables::Pair(tables) => {
                    for table in tables.iter() {
                        self.read_pairs(&table?)?;
                    }
                }
                PositionSubtables::Cursive(tables) => {
                    for table in tables.iter() {
                        let CursivePos::Format1(table) = table? else {
                            return Err(Unsupported);
                        };
                        let glyphs = self.sources_in(&table.coverage()?);
                        self.interactions.join([glyphs, glyphs]);
                    }
                }
                PositionSubtables::Contextual(tables) => {
                    for table in tables.iter() {
                        self.read_context(&table?)?;
                    }
                }
                PositionSubtables::ChainContextual(tables) => {
                    for table in tables.iter() {
                        self.read_chained_context(&table?)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn read_pairs(&mut self, table: &PairPos) -> Result<()> {
        match table {
            PairPos::Format1(table) => {
                for (glyph, pairs) in glyphs_in(&table.coverage()?).zip(table.pair_sets().iter()) {
                    let first = self.sources_of(glyph);
                    if first == 0 {
                        continue;
                    }
                    for pair in pairs?.pair_value_records().iter() {
                        let pair = pair?;
                        let second = self.sources_of(pair.second_glyph().to_u16());
                        self.pair(
                            [first, second],
                            [pair.value_record1(), pair.value_record2()],
                        );
                    }
                }
            }
            PairPos::Format2(table) => {
                let firsts =
                    self.sources_by_class(glyphs_in(&table.coverage()?), table.class_def1())?;
                let seconds =
                    self.sources_by_class(self.glyphs.iter().copied(), table.class_def2())?;
                let values = table.class_value_records();
                for (first_class, first) in firsts.iter() {
                    for (second_class, second) in seconds.iter() {
                        if let Some([value1, value2]) = values.get(first_class, second_class) {
                            self.pair([first, second], [&value1, &value2]);
                        }
                    }
                }
            }
            PairPos::Format3(_) | PairPos::Format4(_) => return Err(Unsupported),
        }
        Ok(())
    }

    fn pair(&mut self, [first, second]: [CharSet; 2], [value1, value2]: [&ValueRecord; 2]) {
        // With a second value, even zero, the second glyph can't also start the next pair.
        if !value2.is_empty() {
            self.interactions.join([first, second]);
        } else if has_effect(value1) {
            for character in chars_in(first) {
                self.interactions.kerned[character] |= second;
            }
        }
    }

    fn read_kern(&mut self, kern: &Kern) -> Result<()> {
        for subtable in kern.subtables() {
            let subtable = subtable?;
            if subtable.is_vertical() {
                continue;
            }
            if subtable.is_cross_stream() || subtable.is_variable() {
                return Err(Unsupported);
            }
            let SubtableKind::Format0(table) = subtable.kind()? else {
                return Err(Unsupported);
            };
            for pair in table.pairs() {
                // Some shapers split this kerning between the two glyphs.
                if pair.value() != 0 {
                    let glyphs = [pair.left(), pair.right()].map(|glyph| glyph.to_u16());
                    self.join_glyphs(glyphs);
                }
            }
        }
        Ok(())
    }

    fn read_context(&mut self, context: &SequenceContext) -> Result<()> {
        match context {
            SequenceContext::Format1(context) => {
                for (glyph, rules) in
                    glyphs_in(&context.coverage()?).zip(context.seq_rule_sets().iter())
                {
                    let Some(rules) = rules.transpose()? else {
                        continue;
                    };
                    for rule in rules.seq_rules().iter() {
                        let glyphs = [glyph].into_iter().chain(ids(rule?.input_sequence()));
                        self.join_glyphs(glyphs);
                    }
                }
            }
            SequenceContext::Format2(context) => {
                let classes = context.class_def();
                let firsts =
                    self.sources_by_class(glyphs_in(&context.coverage()?), classes.clone())?;
                let inputs = self.sources_by_class(self.glyphs.iter().copied(), classes)?;
                for (class, rules) in (0..).zip(context.class_seq_rule_sets().iter()) {
                    let Some(rules) = rules.transpose()? else {
                        continue;
                    };
                    for rule in rules.class_seq_rules().iter() {
                        let positions = [firsts.of(class)]
                            .into_iter()
                            .chain(inputs.of_each(rule?.input_sequence()));
                        self.interactions.join(positions);
                    }
                }
            }
            SequenceContext::Format3(context) => {
                let mut positions = Vec::new();
                for coverage in context.coverages().iter() {
                    positions.push(self.sources_in(&coverage?));
                }
                self.interactions.join(positions);
            }
            SequenceContext::Format4(_)
            | SequenceContext::Format5(_)
            | SequenceContext::Format6(_) => return Err(Unsupported),
        }
        Ok(())
    }

    fn read_chained_context(&mut self, context: &ChainedSequenceContext) -> Result<()> {
        // Backtrack sequences are stored backward, from the glyph right before the input.
        match context {
            ChainedSequenceContext::Format1(context) => {
                for (glyph, rules) in
                    glyphs_in(&context.coverage()?).zip(context.chained_seq_rule_sets().iter())
                {
                    let Some(rules) = rules.transpose()? else {
                        continue;
                    };
                    for rule in rules.chained_seq_rules().iter() {
                        let rule = rule?;
                        let glyphs = ids(rule.backtrack_sequence())
                            .rev()
                            .chain([glyph])
                            .chain(ids(rule.input_sequence()))
                            .chain(ids(rule.lookahead_sequence()));
                        self.join_glyphs(glyphs);
                    }
                }
            }
            ChainedSequenceContext::Format2(context) => {
                let firsts = self
                    .sources_by_class(glyphs_in(&context.coverage()?), context.input_class_def())?;
                let [backtracks, inputs, lookaheads] = [
                    context.backtrack_class_def(),
                    context.input_class_def(),
                    context.lookahead_class_def(),
                ]
                .map(|classes| self.sources_by_class(self.glyphs.iter().copied(), classes));
                let (backtracks, inputs, lookaheads) = (backtracks?, inputs?, lookaheads?);
                for (class, rules) in (0..).zip(context.chained_class_seq_rule_sets().iter()) {
                    let Some(rules) = rules.transpose()? else {
                        continue;
                    };
                    for rule in rules.chained_class_seq_rules().iter() {
                        let rule = rule?;
                        let positions = backtracks
                            .of_each(rule.backtrack_sequence())
                            .rev()
                            .chain([firsts.of(class)])
                            .chain(inputs.of_each(rule.input_sequence()))
                            .chain(lookaheads.of_each(rule.lookahead_sequence()));
                        self.interactions.join(positions);
                    }
                }
            }
            ChainedSequenceContext::Format3(context) => {
                let mut positions = Vec::new();
                for coverage in context.backtrack_coverages().iter() {
                    positions.push(self.sources_in(&coverage?));
                }
                positions.reverse();
                for coverage in context.input_coverages().iter() {
                    positions.push(self.sources_in(&coverage?));
                }
                for coverage in context.lookahead_coverages().iter() {
                    positions.push(self.sources_in(&coverage?));
                }
                self.interactions.join(positions);
            }
            ChainedSequenceContext::Format4(_) | ChainedSequenceContext::Format5(_) => {
                return Err(Unsupported);
            }
        }
        Ok(())
    }

    /// Joins all neighbors in a rule that matches `glyphs`, in order.
    fn join_glyphs(&mut self, glyphs: impl IntoIterator<Item = u16>) {
        let sources = &self.sources;
        let positions = glyphs.into_iter().map(|glyph| sources[usize::from(glyph)]);
        self.interactions.join(positions);
    }

    fn sources_of(&self, glyph: u16) -> CharSet {
        self.sources[usize::from(glyph)]
    }

    fn sources_in(&self, coverage: &CoverageTable) -> CharSet {
        glyphs_in(coverage).fold(0, |sources, glyph| sources | self.sources_of(glyph))
    }

    fn sources_by_class(
        &self,
        glyphs: impl Iterator<Item = u16>,
        classes: Result<ClassDef, ReadError>,
    ) -> Result<SourcesByClass> {
        // Without a table, every glyph is in class 0.
        let classes = match classes {
            Err(ReadError::NullOffset) => None,
            classes => Some(classes?),
        };
        let mut by_class = Vec::new();
        for glyph in glyphs {
            let sources = self.sources_of(glyph);
            if sources != 0 {
                let class = classes
                    .as_ref()
                    .map_or(0, |classes| classes.get(GlyphId16::new(glyph)) as usize);
                if class >= by_class.len() {
                    by_class.resize(class + 1, 0);
                }
                by_class[class] |= sources;
            }
        }
        Ok(SourcesByClass(by_class))
    }
}

/// The characters that the glyphs of each class can come from.
struct SourcesByClass(Vec<CharSet>);

impl SourcesByClass {
    fn of(&self, class: u16) -> CharSet {
        self.0.get(usize::from(class)).copied().unwrap_or(0)
    }

    fn of_each(&self, classes: &[BigEndian<u16>]) -> impl DoubleEndedIterator<Item = CharSet> {
        classes.iter().map(|class| self.of(class.get()))
    }

    fn iter(&self) -> impl Iterator<Item = (u16, CharSet)> {
        (0..)
            .zip(self.0.iter().copied())
            .filter(|(_, sources)| *sources != 0)
    }
}

/// Whether a lookup skips letters or ligatures, so that its rules can reach any distance.
fn skips_letters(flag: LookupFlag) -> bool {
    flag.contains(LookupFlag::IGNORE_BASE_GLYPHS) || flag.contains(LookupFlag::IGNORE_LIGATURES)
}

fn has_effect(value: &ValueRecord) -> bool {
    let start = value.offset();
    value
        .offset_data()
        .as_bytes()
        .get(start..start + value.byte_len())
        .is_none_or(|bytes| bytes.iter().any(|byte| *byte != 0))
}

fn glyphs_in(coverage: &CoverageTable) -> impl Iterator<Item = u16> {
    coverage
        .iter()
        .filter_map(|glyph| u16::try_from(glyph.to_u32()).ok())
}

fn ids(glyphs: &[BigEndian<GlyphId16>]) -> impl DoubleEndedIterator<Item = u16> {
    glyphs.iter().map(|glyph| glyph.get().to_u16())
}

#[cfg(test)]
mod tests {
    use super::*;
    use CharInteraction::{Joined, Kerned};
    use skrifa::{FontRef, MetadataProvider, Tag, raw::TableProvider};

    const LILEX: &[u8] = include_bytes!("../../../assets/fonts/lilex/Lilex-Regular.ttf");
    const IBM_PLEX: &[u8] =
        include_bytes!("../../../assets/fonts/ibm-plex-sans/IBMPlexSans-Regular.ttf");

    fn from_font(font: &[u8]) -> CharInteractions {
        let font = FontRef::new(font).unwrap();
        CharInteractions::from_tables(
            |character| Some(font.charmap().map(character)?.to_u32()),
            |tag| Some(font.data_for_tag(Tag::new(&tag))?.as_bytes()),
        )
        .unwrap()
    }

    #[test]
    fn reads_ligatures_and_kerning() {
        let lilex = from_font(LILEX);
        let plex = from_font(IBM_PLEX);
        for (font, pair, expected) in [
            (&lilex, "->", Joined),
            (&lilex, "0x", Joined),
            (&lilex, "xf", Joined),
            (&lilex, "fi", CharInteraction::None),
            (&lilex, ");", CharInteraction::None),
            (&plex, "fi", Joined),
            (&plex, "/2", Joined),
            (&plex, "1/", Kerned),
            (&plex, "To", Kerned),
            (&plex, "oT", Kerned),
            (&plex, "->", CharInteraction::None),
            // These aren't analyzed, so they count as joined.
            (&lilex, "é", Joined),
            (&lilex, "a\t", Joined),
        ] {
            let &[first, second] = pair.as_bytes() else {
                panic!("{pair} isn't two bytes");
            };
            assert_eq!(font.between(first, second), expected, "{pair}");
        }
    }

    fn pieces<'a>(font: &'a CharInteractions, line: &'a str) -> Vec<(&'a str, usize)> {
        font.pieces(line)
            .map(|piece| (piece.text, piece.len))
            .collect()
    }

    #[test]
    fn cuts_lines_into_pieces() {
        let lilex = from_font(LILEX);
        assert_eq!(pieces(&lilex, ""), []);
        assert_eq!(
            pieces(&lilex, "a->b "),
            [("a", 1), ("->", 2), ("b", 1), (" ", 1)]
        );
        assert_eq!(pieces(&lilex, "né→ab"), [("né→a", "né→a".len()), ("b", 1)]);
        // How `V` is kerned can depend on whether the letters after it form a ligature.
        let mut font = CharInteractions {
            joined: [0; ASCII_LEN],
            kerned: [0; ASCII_LEN],
        };
        font.joined[usize::from(b'f')] = char_set(b'i');
        font.kerned[usize::from(b'V')] = char_set(b'f');
        assert_eq!(pieces(&font, "Vfix"), [("Vfi", 1), ("fi", 2), ("x", 1)]);
    }

    fn table(words: &[u16]) -> Vec<u8> {
        words.iter().flat_map(|word| word.to_be_bytes()).collect()
    }

    /// A `GSUB` or `GPOS` table with the given lookups, each a type, a flag and one subtable.
    fn layout_table(lookups: &[(u16, u16, &[u16])]) -> Vec<u8> {
        const LOOKUP_LIST: u16 = 10;
        const SUBTABLE: u16 = 8;
        let mut words = vec![1, 0, 0, 0, LOOKUP_LIST, lookups.len() as u16];
        let mut offset = 2 + 2 * lookups.len() as u16;
        for (_, _, subtable) in lookups {
            words.push(offset);
            offset += SUBTABLE + 2 * subtable.len() as u16;
        }
        for (kind, flag, subtable) in lookups {
            words.extend([*kind, *flag, 1, SUBTABLE]);
            words.extend(*subtable);
        }
        table(&words)
    }

    /// The joined and kerned pairs of letters in a font with a single table, or `None` if it's
    /// unsupported. Each glyph's id is its character's code.
    fn pairs(tag: &[u8; 4], table: &[u8]) -> Option<[String; 2]> {
        let interactions = CharInteractions::from_tables(
            |character| Some(character.into()),
            |other| (other == *tag).then_some(table),
        )?;
        Some([Joined, Kerned].map(|interaction| {
            let letters = || b'a'..=b'z';
            letters()
                .flat_map(|first| letters().map(move |second| [first, second]))
                .filter(|&[first, second]| interactions.between(first, second) == interaction)
                .map(|pair| String::from_utf8(pair.into()).unwrap())
                .collect::<Vec<_>>()
                .join(" ")
        }))
    }

    fn joined(pairs: &str) -> Option<[String; 2]> {
        Some([pairs.into(), String::new()])
    }

    const A: u16 = b'a' as u16;
    const B: u16 = b'b' as u16;
    const C: u16 = b'c' as u16;
    const X: u16 = b'x' as u16;
    const Y: u16 = b'y' as u16;

    const MULTIPLES: u16 = 2;
    const LIGATURES: u16 = 4;
    const fn ligature(first: u16, second: u16, replacement: u16) -> [u16; 12] {
        [1, 8, 1, 14, 1, 1, first, 1, 4, replacement, 2, second]
    }

    #[test]
    fn follows_substitutions_into_rules() {
        const SINGLES: u16 = 1;
        const ALTERNATES: u16 = 3;
        const SUBSTITUTE: u16 = 200;
        const LIGATURE: u16 = 201;
        let multiple = [1, 8, 1, 14, 1, 1, A, 1, SUBSTITUTE];
        for (kind, substitution) in [
            (SINGLES, &[1, 6, SUBSTITUTE - A, 1, 1, A][..]),
            (SINGLES, &[2, 8, 1, SUBSTITUTE, 1, 1, A]),
            (MULTIPLES, &multiple),
            (ALTERNATES, &multiple),
        ] {
            let mut lookups: [(u16, u16, &[u16]); 3] = [
                (kind, 0, substitution),
                (LIGATURES, 0, &ligature(SUBSTITUTE, B, LIGATURE)),
                (LIGATURES, 0, &ligature(LIGATURE, C, 202)),
            ];
            for _ in 0..2 {
                // The ligature comes from both `a` and `b`, so both are joined to `c`.
                let pairs = pairs(b"GSUB", &layout_table(&lookups));
                assert_eq!(pairs, joined("ab ac bc"), "{substitution:?}");
                // Contexts can apply lookups in any order, so try both.
                lookups.reverse();
            }
        }
    }

    #[test]
    fn joins_the_neighbors_in_every_kind_of_context() {
        const CONTEXTS: u16 = 5;
        const CHAINED_CONTEXTS: u16 = 6;
        const REVERSE_CHAINED_CONTEXTS: u16 = 8;
        // Each of these matches `ab`.
        for (kind, context) in [
            (CONTEXTS, &[1, 8, 1, 14, 1, 1, A, 1, 4, 2, 0, B][..]),
            (
                CONTEXTS,
                &[2, 12, 18, 2, 0, 28, 1, 1, A, 1, A, 2, 1, 2, 1, 4, 2, 0, 2],
            ),
            (CONTEXTS, &[3, 2, 0, 10, 16, 1, 1, A, 1, 1, B]),
        ] {
            let gsub = layout_table(&[(kind, 0, context)]);
            assert_eq!(pairs(b"GSUB", &gsub), joined("ab"), "{context:?}");
        }
        // Each of these matches `a` in `xyab`. The tables store the letters before it backward.
        for (kind, context) in [
            (
                CHAINED_CONTEXTS,
                &[1, 8, 1, 14, 1, 1, A, 1, 4, 2, Y, X, 1, 1, B, 0][..],
            ),
            (
                CHAINED_CONTEXTS,
                &[
                    2, 16, 22, 22, 22, 2, 0, 50, 1, 1, A, 2, 4, A, A, 1, B, B, 2, X, X, 3, Y, Y, 4,
                    1, 4, 2, 4, 3, 1, 1, 2, 0,
                ],
            ),
            (
                CHAINED_CONTEXTS,
                &[
                    3, 2, 18, 24, 1, 30, 1, 36, 0, 1, 1, Y, 1, 1, X, 1, 1, A, 1, 1, B,
                ],
            ),
            (
                REVERSE_CHAINED_CONTEXTS,
                &[
                    1, 18, 2, 24, 30, 1, 36, 1, 200, 1, 1, A, 1, 1, Y, 1, 1, X, 1, 1, B,
                ],
            ),
        ] {
            let gsub = layout_table(&[(kind, 0, context)]);
            assert_eq!(pairs(b"GSUB", &gsub), joined("ab xy ya"), "{context:?}");
        }

        // Matches `a` before class 0, which holds every glyph if there is no class table.
        let context = [
            2, 16, 0, 22, 0, 2, 0, 30, 1, 1, A, 1, A, 1, 1, 1, 4, 0, 1, 1, 0, 0,
        ];
        let gsub = layout_table(&[(CHAINED_CONTEXTS, 0, &context)]);
        let [joined, _] = pairs(b"GSUB", &gsub).unwrap();
        assert_eq!(joined.split(' ').count(), 26);
        assert!(joined.split(' ').all(|pair| pair.starts_with('a')));
    }

    const PAIRS: u16 = 2;
    const ADVANCE: u16 = 4;
    const KERNED_PAIR: [u16; 12] = [1, 12, ADVANCE, 0, 1, 18, 1, 1, A, 1, B, 50];

    #[test]
    fn tells_kerning_from_rules_that_move_both_glyphs() {
        const CURSIVE: u16 = 3;
        let gpos = |kind, subtable: &[u16]| layout_table(&[(kind, 0, subtable)]);
        let kerned = |pairs: &str| Some([String::new(), pairs.into()]);
        assert_eq!(pairs(b"GPOS", &gpos(PAIRS, &KERNED_PAIR)), kerned("ab"));
        let classes = [
            2, 24, ADVANCE, 0, 30, 38, 2, 2, 0, 0, 0, 50, 1, 1, A, 1, A, 1, 1, 1, B, 1, 1,
        ];
        assert_eq!(pairs(b"GPOS", &gpos(PAIRS, &classes)), kerned("ab"));
        let without_effect = [1, 12, ADVANCE, 0, 1, 18, 1, 1, A, 1, B, 0];
        assert_eq!(pairs(b"GPOS", &gpos(PAIRS, &without_effect)), kerned(""));

        let both = [1, 12, ADVANCE, ADVANCE, 1, 18, 1, 1, A, 1, B, 50, 0];
        assert_eq!(pairs(b"GPOS", &gpos(PAIRS, &both)), joined("ab"));
        let cursive = [1, 14, 2, 0, 0, 0, 0, 1, 2, X, Y];
        assert_eq!(
            pairs(b"GPOS", &gpos(CURSIVE, &cursive)),
            joined("xx xy yx yy")
        );
        let kern = table(&[0, 1, 0, 20, 1, 1, 6, 0, 0, A, B, 50]);
        assert_eq!(pairs(b"kern", &kern), joined("ab"));
    }

    /// Flags that make a lookup skip letters. They're harmless if it only places marks or replaces
    /// single glyphs.
    const SKIPS_LETTERS: [LookupFlag; 2] =
        [LookupFlag::IGNORE_BASE_GLYPHS, LookupFlag::IGNORE_LIGATURES];

    #[test]
    fn joins_marks_and_deleted_glyphs_to_everything() {
        let marks = [1, 12, 18, 0, 24, 24, 1, 1, A, 1, 1, B, 0];
        let deleted = [1, 8, 1, 14, 1, 1, A, 0];
        let gdef = table(&[1, 0, 12, 0, 0, 0, 1, A, 1, 3]);
        let lookup =
            |kind, subtable: &[u16]| layout_table(&[(kind, SKIPS_LETTERS[0].to_bits(), subtable)]);
        for (tag, table) in [
            (b"GPOS", lookup(4, &marks)),
            (b"GPOS", lookup(5, &marks)),
            (b"GPOS", lookup(6, &marks)),
            (b"GDEF", gdef),
            (b"GSUB", lookup(MULTIPLES, &deleted)),
        ] {
            let [joined, _] = pairs(tag, &table).unwrap();
            assert_eq!(joined.split(' ').count(), 26 + 25);
            assert!(joined.split(' ').all(|pair| pair.contains('a')));
        }
    }

    #[test]
    fn rejects_fonts_with_rules_that_reach_past_neighbors() {
        let gsub = |second: char, flag: LookupFlag| {
            let ligature = ligature(A, second as u16, 200);
            layout_table(&[(LIGATURES, flag.to_bits(), &ligature)])
        };
        for (second, neighbors) in [('b', "ab"), ('é', "")] {
            for flag in [LookupFlag::empty(), LookupFlag::IGNORE_MARKS] {
                assert_eq!(pairs(b"GSUB", &gsub(second, flag)), joined(neighbors));
            }
            for flag in SKIPS_LETTERS {
                assert_eq!(pairs(b"GSUB", &gsub(second, flag)), None);
            }
        }
        for flag in SKIPS_LETTERS {
            let gpos = layout_table(&[(PAIRS, flag.to_bits(), &KERNED_PAIR)]);
            assert_eq!(pairs(b"GPOS", &gpos), None);
        }

        let truncated = &gsub('b', LookupFlag::empty())[..30];
        assert_eq!(pairs(b"GSUB", truncated), None);
        assert_eq!(pairs(b"morx", &[]), None);
    }
}
