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
const GAP_PER_CHARACTER: f32 = 1.5;
const MAX_TERM_GAP: f32 = 16.0;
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
                for (start, end, tokens) in edges {
                    for token in tokens {
                        if !nodes[start].tokens.contains(&(*token, end)) {
                            nodes[start].tokens.push((*token, end));
                        }
                    }
                }
                let characters = term.chars().filter(|c| c.is_alphanumeric()).count();
                nodes[last].budget =
                    Some((characters as f32 * GAP_PER_CHARACTER).min(MAX_TERM_GAP));
            }
        }
        if nodes[ROOT].tokens.is_empty() {
            return None;
        }
        let pieces = normalized.iter().map(|piece| classify(piece)).collect();
        Some(Self {
            nodes,
            pieces,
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

    /// Tokens that continue a listed term, with their gap to the best token.
    fn close_tokens<'a>(
        &'a self,
        node: usize,
        logits: &'a [f32],
        best: i32,
    ) -> impl Iterator<Item = (f32, i32, usize)> + 'a {
        let best = logits[best as usize];
        self.nodes[node]
            .tokens
            .iter()
            .filter_map(move |&(token, next)| {
                let gap = best - logits.get(token as usize)?;
                (gap <= MAX_STEP_GAP).then_some((gap, token, next))
            })
    }

    fn starts(&self, logits: &[f32], best: i32) -> Vec<i32> {
        // A term never splits a word the model is still spelling.
        if self.piece(best) != Piece::StartsWord {
            return Vec::new();
        }
        let mut close: Vec<_> = self.close_tokens(ROOT, logits, best).collect();
        close.sort_by(|a, b| a.0.total_cmp(&b.0));
        close.truncate(MAX_BRANCHES);
        close.into_iter().map(|(_, token, _)| token).collect()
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

    /// Score the position, let `choose` pick a token and move past it.
    fn step(
        &mut self,
        position: &mut Self::Position,
        choose: &mut dyn FnMut(&[f32]) -> i32,
    ) -> Result<i32, Self::Error>;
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
        let before = bias.map(|_| position.clone());
        let mut starts = Vec::new();
        let token = model.step(&mut position, &mut |logits| {
            let best = argmax(logits).unwrap_or(blank);
            if let Some(bias) = bias {
                if best != blank {
                    starts = bias.starts(logits, best);
                }
            }
            best
        })?;
        if let (Some(bias), Some(before)) = (bias, before) {
            let mut accepted = false;
            for start in starts {
                if let Some((tokens, end)) = follow(model, before.clone(), bias, start)? {
                    output.extend(tokens);
                    position = end;
                    accepted = true;
                    break;
                }
            }
            if accepted {
                continue;
            }
        }
        if token != blank {
            output.push((token, frame));
        }
    }
    Ok(output)
}

type Branch<P> = (Vec<(i32, usize)>, P);

/// Decode the longest listed term beginning with `start`. `None` when the
/// model does not support one to a word boundary.
fn follow<T: Transducer>(
    model: &mut T,
    mut position: T::Position,
    bias: &PhraseBias,
    start: i32,
) -> Result<Option<Branch<T::Position>>, T::Error> {
    let mut node = ROOT;
    let mut spent = 0.0;
    let mut tokens: Vec<(i32, usize)> = Vec::new();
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
        // The token after a complete term belongs to the ordinary decoder.
        let before = complete.then(|| position.clone());
        let mut best = bias.blank;
        let mut next = None;
        let token = model.step(&mut position, &mut |logits| {
            best = argmax(logits).unwrap_or(bias.blank);
            if best == bias.blank {
                return best;
            }
            let ends = complete && bias.piece(best) != Piece::ContinuesWord;
            next = bias
                .close_tokens(node, logits, best)
                .filter(|(_, token, _)| !tokens.is_empty() || *token == start)
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .filter(|(gap, ..)| (*gap <= 0.0 || !ends) && spent + gap <= MAX_TERM_GAP);
            next.map_or(best, |(_, token, _)| token)
        })?;
        if best == bias.blank {
            continue;
        }
        if let Some(before) = before {
            let ends = match bias.piece(best) {
                Piece::ContinuesWord => false,
                Piece::Suffix => word_ends(model, position.clone(), bias)?,
                _ => true,
            };
            if ends {
                finished = Some((tokens.clone(), before));
            }
        }
        let Some((gap, _, target)) = next else {
            return Ok(finished);
        };
        spent += gap;
        node = target;
        tokens.push((token, frame));
    }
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
        let token = model.step(&mut position, &mut |logits| {
            argmax(logits).unwrap_or(bias.blank)
        })?;
        if token != bias.blank {
            return Ok(!matches!(
                bias.piece(token),
                Piece::ContinuesWord | Piece::Suffix
            ));
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VOCAB: [&str; 14] = [
        "<unk>", " the", " C", " K", "ub", "er", "netes", " net", "s", ".", "n", " Az", "ure",
        "<blk>",
    ];
    const BLANK: i32 = 13;

    fn vocab() -> Vec<String> {
        VOCAB.map(str::to_owned).to_vec()
    }

    fn bias(words: &[&str]) -> Option<PhraseBias> {
        let words: Vec<_> = words.iter().map(|word| word.to_string()).collect();
        PhraseBias::new(&words, &vocab(), BLANK)
    }

    /// One token per frame, from fixed scores.
    struct Script(Vec<Vec<f32>>);

    impl Transducer for Script {
        type Position = usize;
        type Error = ();

        fn frame(&self, position: &usize) -> Option<usize> {
            (*position < self.0.len()).then_some(*position)
        }

        fn step(
            &mut self,
            position: &mut usize,
            choose: &mut dyn FnMut(&[f32]) -> i32,
        ) -> Result<i32, ()> {
            let token = choose(&self.0[*position]);
            *position += 1;
            Ok(token)
        }
    }

    /// Each frame names its pieces with their gap to the best score.
    fn run(frames: &[&[(&str, f32)]], bias: Option<&PhraseBias>) -> String {
        let script = frames
            .iter()
            .map(|frame| {
                let mut logits = vec![-50.0; VOCAB.len()];
                for (piece, gap) in *frame {
                    logits[VOCAB.iter().position(|p| p == piece).unwrap()] = -gap;
                }
                logits
            })
            .collect();
        decode(&mut Script(script), 0, BLANK, bias)
            .unwrap()
            .into_iter()
            .map(|(token, _)| VOCAB[token as usize])
            .collect()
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
    fn a_term_may_use_its_whole_budget() {
        let bias = bias(&["Kubernetes"]).unwrap();
        let k: &[(&str, f32)] = &[(" C", 0.0), (" K", 8.0)];
        let ub: &[(&str, f32)] = &[(" the", 0.0), ("ub", 6.0)];
        assert_eq!(run(&[k, ub, ER, NETES], Some(&bias)), " Kubernetes");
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
            // Just over the budget for ten letters, but under the overall cap.
            vec![
                &[(" C", 0.0), (" K", 8.0)],
                &[(" the", 0.0), ("ub", 6.5)],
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
        use std::path::PathBuf;
        use std::time::{Duration, Instant};
        let speech = PathBuf::from(std::env::var("CLAWSCRIBE_BIAS_SPEECH").unwrap());
        let model = PathBuf::from(std::env::var("CLAWSCRIBE_BIAS_MODEL").unwrap());
        let words: Vec<String> = std::fs::read_to_string(speech.join("words.txt"))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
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
                texts.push(transcribe(samples.clone(), &name[..2], words));
                elapsed[index] += started.elapsed();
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
