//! Steers the local greedy transducer decoders towards the custom vocabulary.
//!
//! At the start of each word the decoder also considers the listed terms whose
//! first token scores close to the best one. Such a term is followed on a
//! separate branch and kept only when the model carries it through to a word
//! boundary within a fixed score budget. In every other case the branch is
//! discarded and decoding continues exactly as it would without a vocabulary.
//! A blank is never overridden, so silence cannot turn into a listed term.

use std::collections::{HashMap, HashSet};

const ROOT: usize = 0;
/// Listed terms tried for one spoken word, best first token first.
const MAX_BRANCHES: usize = 3;
/// Largest score gap to the model's own choice for one token.
const MAX_STEP_GAP: f32 = 9.0;
/// Largest total gap for a term, per letter or digit, and overall.
const GAP_PER_CHARACTER: f32 = 1.2;
const MAX_TERM_GAP: f32 = 12.0;
/// Encoder frames (80 ms) without a token that end a completed term, and that
/// abandon an incomplete one.
const BOUNDARY_FRAMES: usize = 8;
const STALLED_FRAMES: usize = 15;

/// Index of the largest value; the last one wins a tie.
pub(crate) fn argmax(values: &[f32]) -> Option<i32> {
    values
        .iter()
        .enumerate()
        .max_by(|(_, a), (_, b)| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
        .map(|(index, _)| index as i32)
}

#[derive(Default)]
struct Node {
    /// Every model token that continues a listed term from here, and where it leads.
    tokens: Vec<(i32, usize)>,
    /// Score budget of the term that ends here.
    budget: Option<f32>,
    /// Largest budget of any term that can still be completed from here.
    reach: f32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Piece {
    Special,
    StartsWord,
    ContinuesWord,
    /// A genitive or plural "s", when nothing else follows in the word.
    Suffix,
    /// Punctuation.
    EndsWord,
}

/// Listed terms spelled out in one model's tokens.
pub(crate) struct PhraseBias {
    nodes: Vec<Node>,
    pieces: Vec<Piece>,
    /// Lowercase letters and digits of each token.
    letters: Vec<String>,
    blank: i32,
}

impl PhraseBias {
    /// `None` when no term can be spelled with the model's tokens.
    pub(crate) fn new(words: &[String], vocab: &[String], blank: i32) -> Option<Self> {
        let normalized: Vec<String> = vocab
            .iter()
            .map(|piece| piece.replace('\u{2581}', " "))
            .collect();
        let mut ids: HashMap<&str, Vec<i32>> = HashMap::new();
        let mut longest = 0;
        for (id, piece) in normalized.iter().enumerate() {
            // A lone word separator would make every word look like a candidate.
            if id as i32 != blank && !piece.trim().is_empty() && !is_special(piece) {
                ids.entry(piece).or_default().push(id as i32);
                longest = longest.max(piece.len());
            }
        }

        let mut nodes = vec![Node::default()];
        // Terms share a node for each common spelling prefix.
        let mut prefixes = HashMap::from([(String::new(), ROOT)]);
        let mut seen = HashSet::new();
        for word in words {
            for term in spellings(word) {
                if !seen.insert(term.clone()) {
                    continue;
                }
                let ends: Vec<usize> = term
                    .char_indices()
                    .map(|(index, _)| index)
                    .skip(1)
                    .chain([term.len()])
                    .collect();
                // Positions from which the term can still be completed.
                let mut useful = HashSet::from([term.len()]);
                let mut edges = Vec::new();
                for start in ends.iter().rev().skip(1).copied().chain([0]) {
                    for end in ends.iter().copied() {
                        if end <= start || end - start > longest || !useful.contains(&end) {
                            continue;
                        }
                        if let Some(tokens) = ids.get(&term[start..end]) {
                            edges.push((start, end, tokens));
                        }
                    }
                    if edges.iter().any(|(from, ..)| *from == start) {
                        useful.insert(start);
                    }
                }
                if !useful.contains(&0) {
                    continue;
                }
                let mut node = |end: usize| {
                    *prefixes.entry(term[..end].to_owned()).or_insert_with(|| {
                        nodes.push(Node::default());
                        nodes.len() - 1
                    })
                };
                let edges: Vec<_> = edges
                    .into_iter()
                    .map(|(start, end, tokens)| (node(start), node(end), tokens))
                    .collect();
                let last = node(term.len());
                let characters = term.chars().filter(|c| c.is_alphanumeric()).count();
                let budget = (characters as f32 * GAP_PER_CHARACTER).min(MAX_TERM_GAP);
                nodes[last].budget = Some(budget);
                nodes[last].reach = nodes[last].reach.max(budget);
                for (start, end, tokens) in edges {
                    nodes[start].reach = nodes[start].reach.max(budget);
                    for token in tokens {
                        if !nodes[start].tokens.contains(&(*token, end)) {
                            nodes[start].tokens.push((*token, end));
                        }
                    }
                }
            }
        }
        if nodes[ROOT].tokens.is_empty() {
            return None;
        }
        let pieces = normalized.iter().map(|piece| classify(piece)).collect();
        let letters = normalized
            .iter()
            .map(|piece| {
                if is_special(piece) {
                    return String::new();
                }
                let letters = piece.chars().filter(|c| c.is_alphanumeric());
                letters.flat_map(char::to_lowercase).collect()
            })
            .collect();
        Some(Self {
            nodes,
            pieces,
            letters,
            blank,
        })
    }

    fn piece(&self, token: i32) -> Piece {
        usize::try_from(token)
            .ok()
            .and_then(|index| self.pieces.get(index))
            .copied()
            .unwrap_or(Piece::Special)
    }

    fn letters(&self, tokens: &[(i32, usize)]) -> String {
        tokens
            .iter()
            .filter_map(|(token, _)| self.letters.get(usize::try_from(*token).ok()?))
            .map(String::as_str)
            .collect()
    }

    /// Tokens that continue a term which can still be completed within its
    /// budget, with their gap to the best token.
    fn close_tokens<'a>(
        &'a self,
        node: usize,
        spent: f32,
        logits: &'a [f32],
        best: i32,
    ) -> impl Iterator<Item = (f32, i32, usize)> + 'a {
        let best = logits[best as usize];
        self.nodes[node]
            .tokens
            .iter()
            .filter_map(move |&(token, next)| {
                let gap = best - logits.get(token as usize)?;
                (gap <= MAX_STEP_GAP && spent + gap <= self.nodes[next].reach)
                    .then_some((gap, token, next))
            })
    }

    fn starts(&self, logits: &[f32], best: i32) -> Vec<(f32, i32, usize)> {
        // A term never splits a word the model is still spelling.
        if self.piece(best) != Piece::StartsWord {
            return Vec::new();
        }
        let mut close: Vec<_> = self.close_tokens(ROOT, 0.0, logits, best).collect();
        close.sort_by(|a, b| a.0.total_cmp(&b.0));
        close.truncate(MAX_BRANCHES);
        close
    }
}

fn is_special(piece: &str) -> bool {
    piece.is_empty() || (piece.starts_with('<') && piece.ends_with('>'))
}

fn classify(piece: &str) -> Piece {
    let mut characters = piece.chars();
    match characters.next() {
        _ if is_special(piece) => Piece::Special,
        Some(' ') if characters.next().is_some_and(char::is_alphanumeric) => Piece::StartsWord,
        _ if piece == "s" => Piece::Suffix,
        Some(first) if first.is_alphanumeric() => Piece::ContinuesWord,
        _ => Piece::EndsWord,
    }
}

/// The listed spelling, and its capitalised form for the start of a sentence.
fn spellings(word: &str) -> Vec<String> {
    let term = word.split_whitespace().collect::<Vec<_>>().join(" ");
    let Some(first) = term.chars().next().filter(|c| c.is_alphanumeric()) else {
        return Vec::new();
    };
    let mut result = vec![format!(" {term}")];
    if first.is_lowercase() {
        let rest = &term[first.len_utf8()..];
        result.push(format!(" {}{rest}", first.to_uppercase()));
    }
    result
}

/// A greedy transducer decoder that can be resumed from a copied position.
pub(crate) trait Transducer {
    /// Predictor state, encoder frame and per-frame token count.
    type Position: Clone;
    type Error;

    /// The current encoder frame, or `None` after the last one.
    fn frame(&self, position: &Self::Position) -> Option<usize>;

    /// Score the position and return the token that `choose` picks.
    fn score(
        &mut self,
        position: &Self::Position,
        choose: &mut dyn FnMut(&[f32]) -> i32,
    ) -> Result<i32, Self::Error>;

    /// Move past the position that was scored last. When that score picked a
    /// real token, copies of the position may advance with other real tokens.
    fn advance(&mut self, position: &mut Self::Position, token: i32) -> Result<(), Self::Error>;
}

/// A listed term being followed: its tokens so far and where they lead.
struct Branch<P> {
    tokens: Vec<(i32, usize)>,
    position: P,
    node: usize,
    spent: f32,
}

/// Decode all frames into `(token, frame)` pairs without blanks.
pub(crate) fn decode<T: Transducer>(
    model: &mut T,
    mut position: T::Position,
    blank: i32,
    bias: Option<&PhraseBias>,
) -> Result<Vec<(i32, usize)>, T::Error> {
    let mut output = Vec::new();
    while let Some(frame) = model.frame(&position) {
        let mut starts = Vec::new();
        let token = model.score(&position, &mut |logits| {
            let best = argmax(logits).unwrap_or(blank);
            if let Some(bias) = bias {
                if best != blank {
                    starts = bias.starts(logits, best);
                }
            }
            best
        })?;
        // One score serves every branch and the ordinary path.
        let mut branches = Vec::with_capacity(starts.len());
        let before = (!starts.is_empty()).then(|| position.clone());
        model.advance(&mut position, token)?;
        for (spent, start, node) in starts {
            let position = match &before {
                Some(before) if start != token => {
                    let mut other = before.clone();
                    model.advance(&mut other, start)?;
                    other
                }
                _ => position.clone(),
            };
            branches.push(Branch {
                tokens: vec![(start, frame)],
                position,
                node,
                spent,
            });
        }
        let mut accepted = false;
        if let Some(bias) = bias {
            for branch in branches {
                let start_gap = branch.spent;
                if let Some((tokens, end)) = follow(model, bias, branch)? {
                    let ordinary = (token, frame);
                    match compare(model, bias, &tokens, start_gap, &end, ordinary, &position)? {
                        // The model heard this listed term by itself.
                        Verdict::Same => break,
                        Verdict::Worse => continue,
                        Verdict::Better => {}
                    }
                    output.extend(tokens);
                    position = end;
                    accepted = true;
                    break;
                }
            }
        }
        if !accepted && token != blank {
            output.push((token, frame));
        }
    }
    Ok(output)
}

type Term<P> = (Vec<(i32, usize)>, P);

/// Decode the longest listed term that continues `branch`. `None` when the
/// model does not support one to a word boundary.
fn follow<T: Transducer>(
    model: &mut T,
    bias: &PhraseBias,
    branch: Branch<T::Position>,
) -> Result<Option<Term<T::Position>>, T::Error> {
    let Branch {
        mut tokens,
        mut position,
        mut node,
        mut spent,
    } = branch;
    // The longest term so far that reached a word boundary. It stands when a
    // longer listed phrase starting with it does not work out.
    let mut finished = None;
    loop {
        let complete = bias.nodes[node]
            .budget
            .is_some_and(|budget| spent <= budget);
        let Some(frame) = model.frame(&position) else {
            return Ok(if complete {
                Some((tokens, position))
            } else {
                finished
            });
        };
        if let Some((_, last)) = tokens.last() {
            let silent = frame - last;
            if complete && silent >= BOUNDARY_FRAMES {
                return Ok(Some((tokens, position)));
            }
            if silent >= STALLED_FRAMES {
                return Ok(finished);
            }
        }
        let mut best = bias.blank;
        let mut next = None;
        let token = model.score(&position, &mut |logits| {
            best = argmax(logits).unwrap_or(bias.blank);
            if best == bias.blank {
                return best;
            }
            next = bias
                .close_tokens(node, spent, logits, best)
                .min_by(|a, b| a.0.total_cmp(&b.0));
            next.map_or(best, |(_, token, _)| token)
        })?;
        let mut before = None;
        let mut suffixed = None;
        if complete && best != bias.blank && bias.piece(best) != Piece::ContinuesWord {
            // The token after the term belongs to the ordinary decoder.
            before = Some((tokens.clone(), position.clone()));
            if bias.piece(best) == Piece::Suffix {
                let mut after = position.clone();
                model.advance(&mut after, best)?;
                suffixed = Some(after);
            }
        }
        if best == bias.blank {
            model.advance(&mut position, token)?;
        } else if let Some((gap, _, target)) = next {
            spent += gap;
            node = target;
            tokens.push((token, frame));
            model.advance(&mut position, token)?;
        }
        if before.is_some()
            && match suffixed {
                Some(after) => word_ends(model, after, bias)?,
                None => true,
            }
        {
            finished = before;
        }
        if best != bias.blank && next.is_none() {
            return Ok(finished);
        }
    }
}

enum Verdict {
    Better,
    Same,
    Worse,
}

/// Whether a finished term says something else than the ordinary decoder does
/// up to the same frame, without leaving out speech. The decoder keeps its own
/// spelling when only case or spacing differ: the text correction fixes those,
/// and steering would disturb the words that follow. A term that fits better at
/// a later word is left for that word, so it cannot swallow the one before it.
fn compare<T: Transducer>(
    model: &mut T,
    bias: &PhraseBias,
    term: &[(i32, usize)],
    start_gap: f32,
    end: &T::Position,
    first: (i32, usize),
    after_first: &T::Position,
) -> Result<Verdict, T::Error> {
    let end = model.frame(end).unwrap_or(usize::MAX);
    let mut position = after_first.clone();
    let mut ordinary = vec![first];
    let start = term.first().map_or(bias.blank, |(token, _)| *token);
    let mut fits_later = false;
    while let Some(frame) = model.frame(&position).filter(|frame| *frame < end) {
        let token = model.score(&position, &mut |logits| {
            let best = argmax(logits).unwrap_or(bias.blank);
            if bias.piece(best) == Piece::StartsWord {
                let gap = logits[best as usize] - logits[start as usize];
                fits_later |= gap < start_gap;
            }
            best
        })?;
        if token != bias.blank {
            ordinary.push((token, frame));
        }
        model.advance(&mut position, token)?;
    }
    let term = bias.letters(term);
    let ordinary = bias.letters(&ordinary);
    let heard = ordinary.chars().count();
    let said = term.chars().count();
    Ok(if ordinary.starts_with(&term) {
        Verdict::Same
    } else if fits_later || heard > said + (said / 4).max(3) {
        Verdict::Worse
    } else {
        Verdict::Better
    })
}

/// Whether the model's own next token leaves the current word.
fn word_ends<T: Transducer>(
    model: &mut T,
    mut position: T::Position,
    bias: &PhraseBias,
) -> Result<bool, T::Error> {
    let start = model.frame(&position);
    while let (Some(start), Some(frame)) = (start, model.frame(&position)) {
        if frame - start >= BOUNDARY_FRAMES {
            break;
        }
        let token = model.score(&position, &mut |logits| {
            argmax(logits).unwrap_or(bias.blank)
        })?;
        if token != bias.blank {
            return Ok(!matches!(
                bias.piece(token),
                Piece::ContinuesWord | Piece::Suffix
            ));
        }
        model.advance(&mut position, token)?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VOCAB: [&str; 15] = [
        "<unk>", " the", " C", " K", "ub", "er", "netes", " net", "s", ".", "n", " Az", "ure",
        " azure", "<blk>",
    ];
    const BLANK: i32 = 14;

    fn vocab() -> Vec<String> {
        VOCAB.map(str::to_owned).to_vec()
    }

    fn bias(words: &[&str]) -> Option<PhraseBias> {
        let words: Vec<_> = words.iter().map(|word| word.to_string()).collect();
        PhraseBias::new(&words, &vocab(), BLANK)
    }

    /// One token per frame, from fixed scores. Counts the scored positions.
    struct Script {
        frames: Vec<Vec<f32>>,
        /// Scores after another token than the model's own was taken.
        steered: Vec<Vec<f32>>,
        scored: usize,
    }

    impl Transducer for Script {
        type Position = (usize, bool);
        type Error = ();

        fn frame(&self, position: &Self::Position) -> Option<usize> {
            (position.0 < self.frames.len()).then_some(position.0)
        }

        fn score(
            &mut self,
            position: &Self::Position,
            choose: &mut dyn FnMut(&[f32]) -> i32,
        ) -> Result<i32, ()> {
            self.scored += 1;
            let frames = if position.1 {
                &self.steered
            } else {
                &self.frames
            };
            Ok(choose(&frames[position.0]))
        }

        fn advance(&mut self, position: &mut Self::Position, token: i32) -> Result<(), ()> {
            position.1 |= argmax(&self.frames[position.0]) != Some(token);
            position.0 += 1;
            Ok(())
        }
    }

    type Frame<'a> = &'a [(&'a str, f32)];

    /// Each frame names its pieces with their gap to the best score.
    fn scores(frames: &[Frame]) -> Vec<Vec<f32>> {
        frames
            .iter()
            .map(|frame| {
                let mut logits = vec![-50.0; VOCAB.len()];
                for (piece, gap) in *frame {
                    logits[VOCAB.iter().position(|p| p == piece).unwrap()] = -gap;
                }
                logits
            })
            .collect()
    }

    fn run(frames: &[Frame], bias: Option<&PhraseBias>) -> String {
        run_counted(frames, bias).0
    }

    fn run_steered(frames: &[Frame], steered: &[Frame], bias: &PhraseBias) -> String {
        run_script(frames, steered, Some(bias)).0
    }

    fn run_counted(frames: &[Frame], bias: Option<&PhraseBias>) -> (String, usize) {
        run_script(frames, frames, bias)
    }

    fn run_script(
        frames: &[Frame],
        steered: &[Frame],
        bias: Option<&PhraseBias>,
    ) -> (String, usize) {
        let mut script = Script {
            frames: scores(frames),
            steered: scores(steered),
            scored: 0,
        };
        let text = decode(&mut script, (0, false), BLANK, bias)
            .unwrap()
            .into_iter()
            .map(|(token, _)| VOCAB[token as usize])
            .collect();
        (text, script.scored)
    }

    const HEARD_C: &[(&str, f32)] = &[(" C", 0.0), (" K", 2.0)];
    const UB: &[(&str, f32)] = &[("ub", 0.0)];
    const ER: &[(&str, f32)] = &[("er", 0.0)];
    const NETES: &[(&str, f32)] = &[(" net", 0.0), ("netes", 1.0)];
    const THE: &[(&str, f32)] = &[(" the", 0.0)];
    const QUIET: &[(&str, f32)] = &[("<blk>", 0.0), (" K", 0.1)];

    #[test]
    fn a_close_listed_term_replaces_the_models_own_choice() {
        let bias = bias(&["Kubernetes"]).unwrap();
        let frames = [THE, HEARD_C, UB, QUIET, ER, NETES, THE];
        assert_eq!(run(&frames, None), " the Cuber net the");
        assert_eq!(run(&frames, Some(&bias)), " the Kubernetes the");
        // The segment, a pause, punctuation and a genitive also end a word.
        assert_eq!(run(&frames[..6], Some(&bias)), " the Kubernetes");
        let mut pause = frames[..6].to_vec();
        pause.extend([QUIET; 12]);
        assert_eq!(run(&pause, Some(&bias)), " the Kubernetes");
        for ending in [".", "s"] {
            let ending: &[(&str, f32)] = &[(ending, 0.0)];
            let text = run(&[HEARD_C, UB, ER, NETES, ending], Some(&bias));
            assert_eq!(text, format!(" Kubernetes{}", ending[0].0));
        }
    }

    #[test]
    fn hopeless_terms_cost_no_extra_scores() {
        // Two letters allow a gap of 3, which the first token already exceeds.
        let short = bias(&["Ku", "K."]).unwrap();
        let frames: [Frame; 3] = [&[(" C", 0.0), (" K", 4.0)], QUIET, THE];
        assert_eq!(run_counted(&frames, Some(&short)).1, frames.len());
        // An accepted term reuses the score of its first token.
        let long = bias(&["Kubernetes"]).unwrap();
        // Only the check against the ordinary decoder follows it.
        let frames = [HEARD_C, UB, ER, NETES];
        assert_eq!(run_counted(&frames, Some(&long)).1, 2 * frames.len() - 1);
    }

    #[test]
    fn a_term_never_replaces_the_same_letters_or_more_speech() {
        // Same letters, other case and spacing: left to the text correction.
        let split = bias(&["Azure"]).unwrap();
        let whole: &[(&str, f32)] = &[(" azure", 0.0), (" Az", 1.0)];
        let ure: &[(&str, f32)] = &[("ure", 0.0)];
        let blank: &[(&str, f32)] = &[("<blk>", 0.0)];
        let text = run_steered(&[whole, blank], &[whole, ure], &split);
        assert_eq!(text, " azure");

        // Steering made the model skip words that it otherwise hears.
        let short = bias(&["Kub"]).unwrap();
        let heard = [HEARD_C, UB, THE, UB, NETES, THE, QUIET, QUIET, QUIET, QUIET];
        let mut skipped = heard;
        skipped[2..].fill(QUIET);
        assert_eq!(run_steered(&heard, &skipped, &short), run(&heard, None),);
        assert_eq!(run_steered(&heard, &heard, &short), " Kub theub net the");
    }

    #[test]
    fn a_term_may_use_its_whole_budget() {
        // Three letters allow a gap of 3.6.
        let bias = bias(&["Kub"]).unwrap();
        let k: Frame = &[(" C", 0.0), (" K", 2.0)];
        for (gap, expected) in [(1.5, " Kub"), (1.7, " C the")] {
            let ub: Frame = &[(" the", 0.0), ("ub", gap)];
            assert_eq!(run(&[k, ub], Some(&bias)), expected);
        }
    }

    #[test]
    fn a_dropped_term_leaves_the_other_candidates_a_chance() {
        // " Az" is closer at first, but fits the next word better.
        let first: Frame = &[(" C", 0.0), (" Az", 1.0), (" K", 2.0)];
        let second: Frame = &[(" C", 0.0), (" Az", 0.5), ("ub", 1.0), ("ure", 1.0)];
        let third: Frame = &[(" the", 0.0), ("er", 2.0)];
        let frames = [first, second, third, NETES, THE];
        let both = bias(&["Azure", "Kubernetes"]).unwrap();
        assert_eq!(run(&frames, Some(&both)), " Kubernetes the");
        // A listed term that the model hears by itself is not replaced.
        let k: Frame = &[(" K", 0.0), (" Az", 1.0)];
        let ub: Frame = &[("ub", 0.0), ("ure", 1.0)];
        let heard = bias(&["Azure", "Kub"]).unwrap();
        assert_eq!(run(&[k, ub, THE], Some(&heard)), " Kub the");
    }

    #[test]
    fn a_term_starts_at_the_word_that_fits_it_best() {
        let bias = bias(&["Kubernetes"]).unwrap();
        // " K" is possible for " the" but closer for " C", which follows it.
        let early: Frame = &[(" the", 0.0), (" K", 4.0)];
        let steered = [early, &[("<blk>", 0.0)], UB, ER, NETES, THE];
        let frames = [early, HEARD_C, UB, ER, NETES, THE];
        assert_eq!(run_steered(&frames, &steered, &bias), " the Kubernetes the");
        assert_eq!(run(&frames, Some(&bias)), " the Kubernetes the");
    }

    #[test]
    fn an_unsupported_term_leaves_the_result_unchanged() {
        let bias = bias(&["Kubernetes"]).unwrap();
        let n: &[(&str, f32)] = &[("n", 0.0)];
        let stalled = [&[HEARD_C, UB, ER][..], &[QUIET; 20], &[NETES]].concat();
        for frames in [
            // Never completed.
            vec![HEARD_C, UB, ER, THE],
            // Part of a longer word.
            vec![HEARD_C, UB, ER, NETES, n],
            // Too far from the model's own choice, at once or in total.
            vec![&[(" C", 0.0), (" K", 9.5)], UB, ER, NETES],
            vec![
                &[(" C", 0.0), (" K", 8.5)],
                &[(" the", 0.0), ("ub", 8.0)],
                ER,
                NETES,
            ],
            // An "s" that belongs to a longer word.
            vec![HEARD_C, UB, ER, NETES, &[("s", 0.0)], QUIET, n],
            // Silence and the middle of a word never start a term.
            vec![QUIET, UB, ER, NETES],
            vec![&[("n", 0.0), (" K", 0.1)], UB, ER, NETES],
            // The rest arrives much later.
            stalled,
        ] {
            assert_eq!(run(&frames, Some(&bias)), run(&frames, None));
        }
    }

    #[test]
    fn terms_are_found_in_every_spelling_the_model_can_use() {
        let bias = bias(&["  Kuber   net ", "kub", "日本"]).unwrap();
        let ends = |tokens: &[&str]| {
            let end = tokens.iter().try_fold(ROOT, |node, piece| {
                let id = VOCAB.iter().position(|p| p == piece)? as i32;
                bias.nodes[node]
                    .tokens
                    .iter()
                    .find(|(token, _)| *token == id)
                    .map(|(_, next)| *next)
            });
            end.is_some_and(|node| bias.nodes[node].budget.is_some())
        };
        assert!(ends(&[" K", "ub", "er", " net"]));
        assert!(ends(&[" K", "ub"]));
        assert!(!ends(&[" K", "ub", "er"]));
        assert!(super::tests::bias(&["日本", "-", ""]).is_none());
        assert!(super::tests::bias(&[]).is_none());
    }

    #[test]
    fn a_longer_listed_phrase_wins_over_its_first_word() {
        let bias = bias(&["Azure", "Azure Kubernetes"]).unwrap();
        let azure: &[(&str, f32)] = &[(" the", 0.0), (" Az", 3.0)];
        let ure: &[(&str, f32)] = &[("ure", 0.0)];
        let k: &[(&str, f32)] = &[(" K", 0.0)];
        let text = run(&[azure, ure, k, UB, ER, NETES], Some(&bias));
        assert_eq!(text, " Azure Kubernetes");
        assert_eq!(run(&[azure, ure, THE], Some(&bias)), " Azure the");
        // The second word is recognized as well, not only taken when certain.
        let text = run(&[azure, ure, HEARD_C, UB, ER, NETES], Some(&bias));
        assert_eq!(text, " Azure Kubernetes");
        // The first word stands when the longer phrase does not work out.
        let n: &[(&str, f32)] = &[("n", 0.0)];
        assert_eq!(run(&[azure, ure, k, UB, n], Some(&bias)), " Azure Kubn");
        assert_eq!(run(&[azure, ure, k, UB], Some(&bias)), " Azure Kub");
    }

    /// Opt-in comparison with installed models and local speech.
    /// `CLAWSCRIBE_BIAS_SPEECH` holds `<de|en>-<name>.s16le` files (16 kHz mono)
    /// and `words.txt`; `CLAWSCRIBE_BIAS_MODEL` is one model folder. The output
    /// contains the transcripts, so do not share it for private recordings.
    #[test]
    #[ignore = "needs installed models and local speech files"]
    fn compare_recognition_with_and_without_vocabulary() {
        use crate::audio::vocabulary::{Vocabulary, DEFAULT_THRESHOLD};
        use std::path::PathBuf;
        use std::time::{Duration, Instant};
        let speech = PathBuf::from(std::env::var("CLAWSCRIBE_BIAS_SPEECH").unwrap());
        let model = PathBuf::from(std::env::var("CLAWSCRIBE_BIAS_MODEL").unwrap());
        let words: Vec<String> = std::fs::read_to_string(speech.join("words.txt"))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        // Both sides get the text correction, as in the app.
        let correction = Vocabulary::new(words.clone());
        let name = model.file_name().unwrap().to_string_lossy().into_owned();
        let mut transcribe: Box<dyn FnMut(Vec<f32>, &str, &[String]) -> String> = if name
            .starts_with("nemotron")
        {
            let mut model =
                crate::nemotron_engine::model::NemotronModel::new(&model, name.ends_with("fp16"))
                    .unwrap();
            Box::new(move |samples, language, words| {
                model.set_vocabulary(words);
                let slot = model.resolve_lang_slot(Some(language)).unwrap();
                model.transcribe_samples(samples, slot).unwrap()
            })
        } else {
            let suffix = name.rsplit('-').next().unwrap().to_owned();
            let mut model =
                crate::parakeet_engine::ParakeetModel::new(&model, Some(&suffix), false).unwrap();
            Box::new(move |samples, _, words| {
                model.set_vocabulary(words);
                model.transcribe_samples(samples).unwrap().text
            })
        };
        let mut files: Vec<_> = std::fs::read_dir(&speech)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|e| e == "s16le"))
            .collect();
        files.sort();
        let mut elapsed = [Duration::ZERO; 2];
        for path in files {
            let name = path.file_stem().unwrap().to_string_lossy().into_owned();
            let samples: Vec<f32> = std::fs::read(&path)
                .unwrap()
                .chunks_exact(2)
                .map(|pair| i16::from_le_bytes([pair[0], pair[1]]) as f32 / 32768.0)
                .collect();
            let mut texts = Vec::new();
            for (index, words) in [&[][..], &words[..]].into_iter().enumerate() {
                let started = Instant::now();
                let text = transcribe(samples.clone(), &name[..2], words);
                elapsed[index] += started.elapsed();
                texts.push(correction.correct(&text, DEFAULT_THRESHOLD).0);
            }
            if texts[0] == texts[1] {
                println!("= {name}: {}", texts[0].trim());
            } else {
                println!(
                    "- {name}: {}\n+ {name}: {}",
                    texts[0].trim(),
                    texts[1].trim()
                );
            }
        }
        println!("time without {:?}, with {:?}", elapsed[0], elapsed[1]);
    }
}
