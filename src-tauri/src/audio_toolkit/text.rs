use natural::phonetics::soundex;
use once_cell::sync::Lazy;
use regex::Regex;
use std::borrow::Cow;
use strsim::levenshtein;

const ASR_PROMPT_LEAK_FRAGMENTS: &[&str] = &[
    "Transcribe short desktop dictation accurately.",
    "The speaker may be quiet, fast, or mumbled.",
    "If speech is present, transcribe the spoken words verbatim with normal punctuation.",
    "Preserve spoken filler words and hesitation sounds such as um, uh, uhm, and uhh.",
];
const MAX_CUSTOM_WORD_NGRAM: usize = 4;
const NGRAM_ADDITIONAL_TOKEN_PENALTY: f64 = 0.03;
const PHONETIC_SCORE_FACTOR: f64 = 0.3;

/// Builds an n-gram string by cleaning and concatenating words
///
/// Strips punctuation from each word, lowercases, and joins without spaces.
/// This allows matching "Charge B" against "ChargeBee".
fn build_ngram(words: &[&str]) -> String {
    words
        .iter()
        .map(|w| {
            w.trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase()
        })
        .collect::<Vec<_>>()
        .concat()
}

// One edit can add or remove at most one distinct character in each direction.
// Collisions in the low six bits only weaken this lower bound on edit distance.
fn character_mask(word: &str) -> u64 {
    word.chars()
        .fold(0, |mask, c| mask | 1u64.wrapping_shl(c as u32))
}

/// Finds the best matching custom word for a candidate string
///
/// Uses Levenshtein distance and Soundex phonetic matching to find
/// the best match above the given threshold.
///
/// # Arguments
/// * `candidate` - The cleaned/lowercased candidate string to match
/// * `custom_words` - Original custom words (for returning the replacement)
/// * `custom_words_nospace` - Lowercased, space-free custom words with their character masks
/// * `threshold` - Maximum similarity score to accept
///
/// # Returns
/// The best matching custom word and its score, if any match was found
fn find_best_match<'a>(
    candidate: &str,
    custom_words: &'a [String],
    custom_words_nospace: &[(String, u64)],
    threshold: f64,
) -> Option<(&'a String, f64)> {
    if candidate.is_empty() || candidate.len() > 50 {
        return None;
    }

    let mut best_match: Option<&String> = None;
    let mut best_score = f64::MAX;

    let mask = character_mask(candidate);
    let first = candidate.as_bytes()[0];
    for (i, (custom_word_nospace, other_mask)) in custom_words_nospace.iter().enumerate() {
        // Skip if lengths are too different (optimization + prevents over-matching)
        // Use percentage-based check: max 25% length difference (prevents n-grams from
        // matching significantly shorter custom words, e.g., "openaigpt" vs "openai")
        let len_diff = (candidate.len() as i32 - custom_word_nospace.len() as i32).abs() as f64;
        let max_len = candidate.len().max(custom_word_nospace.len()) as f64;
        let max_allowed_diff = (max_len * 0.25).max(2.0); // At least 2 chars difference allowed
        if len_diff > max_allowed_diff || custom_word_nospace.is_empty() {
            continue;
        }

        // Soundex preserves the leading letter. Assume a possible discount for
        // non-letters and Unicode, whose initial byte need not be a letter.
        let other_first = custom_word_nospace.as_bytes()[0];
        let may_sound_alike = first == other_first
            || !first.is_ascii_alphabetic()
            || !other_first.is_ascii_alphabetic();
        let min_edits = (mask & !other_mask)
            .count_ones()
            .max((other_mask & !mask).count_ones());
        let mut min_score = min_edits as f64 / max_len;
        if may_sound_alike {
            min_score *= PHONETIC_SCORE_FACTOR;
        }
        if min_score >= threshold || min_score >= best_score {
            continue;
        }

        let levenshtein_score = levenshtein(candidate, custom_word_nospace) as f64 / max_len;
        let phonetic_match = may_sound_alike && soundex(candidate, custom_word_nospace);

        // Combine scores: favor phonetic matches, but also consider string similarity
        let combined_score = if phonetic_match {
            levenshtein_score * PHONETIC_SCORE_FACTOR
        } else {
            levenshtein_score
        };

        // Accept if the score is good enough (configurable threshold)
        if combined_score < threshold && combined_score < best_score {
            best_match = Some(&custom_words[i]);
            best_score = combined_score;
        }
    }

    best_match.map(|m| (m, best_score))
}

/// Applies custom word corrections to transcribed text using fuzzy matching
///
/// This function corrects words in the input text by finding the best matches
/// from a list of custom words using a combination of:
/// - Levenshtein distance for string similarity
/// - Soundex phonetic matching for pronunciation similarity
/// - N-gram matching for multi-word speech artifacts (e.g., "Charge B" -> "ChargeBee")
///
/// # Arguments
/// * `text` - The input text to correct
/// * `custom_words` - List of custom words to match against
/// * `threshold` - Maximum similarity score to accept (0.0 = exact match, 1.0 = any match)
///
/// # Returns
/// The corrected text with custom words applied
pub fn apply_custom_words(text: &str, custom_words: &[String], threshold: f64) -> String {
    if custom_words.is_empty() {
        return text.to_string();
    }

    let custom_words_nospace: Vec<_> = custom_words
        .iter()
        .map(|w| {
            let word = w.to_lowercase().replace(' ', "");
            let mask = character_mask(&word);
            (word, mask)
        })
        .collect();

    let words: Vec<&str> = text.split_whitespace().collect();
    let mut result = Vec::new();
    let mut i = 0;

    while i < words.len() {
        let mut best_match: Option<(usize, &String, f64)> = None;

        // Prefer the closest match, using the longer n-gram only as a tiebreaker.
        // A longest-first match can consume an unrelated preceding word when a
        // shorter exact pronunciation is available (for example, "è Charge B").
        for n in (1..=MAX_CUSTOM_WORD_NGRAM).rev() {
            if i + n > words.len() {
                continue;
            }

            let ngram_words = &words[i..i + n];
            let ngram = build_ngram(ngram_words);

            if let Some((replacement, score)) =
                find_best_match(&ngram, custom_words, &custom_words_nospace, threshold)
            {
                let adjusted_score =
                    score + (n.saturating_sub(1) as f64 * NGRAM_ADDITIONAL_TOKEN_PENALTY);
                let better_match_starts_at_next_word = n > 1
                    && (1..=MAX_CUSTOM_WORD_NGRAM.min(words.len().saturating_sub(i + 1))).any(
                        |next_n| {
                            let next_candidate = build_ngram(&words[i + 1..i + 1 + next_n]);
                            find_best_match(
                                &next_candidate,
                                custom_words,
                                &custom_words_nospace,
                                threshold,
                            )
                            .map(|(next_replacement, next_score)| {
                                let next_adjusted_score = next_score
                                    + (next_n.saturating_sub(1) as f64
                                        * NGRAM_ADDITIONAL_TOKEN_PENALTY);
                                next_replacement == replacement
                                    && next_adjusted_score <= adjusted_score
                            })
                            .unwrap_or(false)
                        },
                    );
                if better_match_starts_at_next_word {
                    continue;
                }

                let should_replace = best_match
                    .as_ref()
                    .map(|(best_n, _, best_score)| {
                        adjusted_score < *best_score
                            || (adjusted_score == *best_score && n > *best_n)
                    })
                    .unwrap_or(true);
                if should_replace {
                    best_match = Some((n, replacement, adjusted_score));
                }
            }
        }

        if let Some((n, replacement, _)) = best_match {
            let ngram_words = &words[i..i + n];
            let (prefix, _) = extract_punctuation(ngram_words[0]);
            let (_, suffix) = extract_punctuation(ngram_words[n - 1]);
            let corrected = preserve_case_pattern(ngram_words[0], replacement);

            result.push(format!("{}{}{}", prefix, corrected, suffix));
            i += n;
        } else {
            result.push(words[i].to_string());
            i += 1;
        }
    }

    result.join(" ")
}

/// Preserves the case pattern of the original word when applying a replacement
fn preserve_case_pattern(original: &str, replacement: &str) -> String {
    if original.chars().all(|c| c.is_uppercase()) {
        replacement.to_uppercase()
    } else if original.chars().next().map_or(false, |c| c.is_uppercase()) {
        let mut chars: Vec<char> = replacement.chars().collect();
        if let Some(first_char) = chars.get_mut(0) {
            *first_char = first_char.to_uppercase().next().unwrap_or(*first_char);
        }
        chars.into_iter().collect()
    } else {
        replacement.to_string()
    }
}

/// Extracts punctuation prefix and suffix from a word
fn extract_punctuation(word: &str) -> (&str, &str) {
    let punctuation = |c: char| !c.is_alphanumeric();
    let prefix_end = word.len() - word.trim_start_matches(punctuation).len();
    let suffix_start = word.trim_end_matches(punctuation).len();
    (&word[..prefix_end], &word[suffix_start..])
}

/// Filler words to remove from transcriptions
const FILLER_WORDS: &[&str] = &[
    "uh", "um", "uhm", "umm", "uhh", "uhhh", "ah", "eh", "hmm", "hm", "mmm", "mm", "mh", "ha",
    "ehh",
];

fn is_short_repetition(first: &str, next: &str) -> bool {
    if first.is_ascii() && next.is_ascii() {
        return first.len() <= 2
            && first.eq_ignore_ascii_case(next)
            && first.bytes().all(|b| b.is_ascii_alphabetic());
    }

    // Count bytes after lowercasing (K becomes k). A context-dependent
    // final sigma and its preceding letter cannot fit in two bytes.
    let mut bytes = 0;
    let mut other = next.chars().flat_map(char::to_lowercase);
    for ch in first.chars().flat_map(char::to_lowercase) {
        bytes += ch.len_utf8();
        if bytes > 2 || !ch.is_alphabetic() || other.next() != Some(ch) {
            return false;
        }
    }
    other.next().is_none()
}

/// Normalize whitespace and keep only the first word of a stutter run of three or more.
fn collapse_stutters(text: &str) -> String {
    let mut words = text.split_whitespace().peekable();
    let mut result = String::with_capacity(text.len());

    while let Some(first) = words.next() {
        if !result.is_empty() {
            result.push(' ');
        }
        result.push_str(first);

        let repeats = |next: &&str| is_short_repetition(first, next);
        if let Some(second) = words.next_if(repeats) {
            if words.next_if(repeats).is_none() {
                result.push(' ');
                result.push_str(second);
            } else {
                while words.next_if(repeats).is_some() {}
            }
        }
    }

    result
}

/// Pre-compiled filler word patterns (built lazily)
static FILLER_PATTERNS: Lazy<Vec<Regex>> = Lazy::new(|| {
    FILLER_WORDS
        .iter()
        .map(|word| {
            // Match filler word with word boundaries, optionally followed by comma or period
            Regex::new(&format!(r"(?i)\b{}\b[,.]?", regex::escape(word))).unwrap()
        })
        .collect()
});

static ASR_PROMPT_LEAK_PATTERNS: Lazy<Vec<Regex>> = Lazy::new(|| {
    ASR_PROMPT_LEAK_FRAGMENTS
        .iter()
        .map(|fragment| Regex::new(&format!(r"(?i){}", regex::escape(fragment))).unwrap())
        .collect()
});

/// Filters transcription output by removing filler words and stutter artifacts.
///
/// This function cleans up raw transcription text by:
/// 1. Removing known ASR prompt leakage
/// 2. Removing filler words (uh, um, hmm, etc.)
/// 3. Collapsing repeated 1-2 letter stutters (e.g., "wh wh wh" -> "wh")
/// 4. Cleaning up excess whitespace
///
/// # Arguments
/// * `text` - The raw transcription text to filter
///
/// # Returns
/// The filtered text with filler words and stutters removed
pub fn filter_transcription_output(text: &str) -> String {
    let mut filtered = Cow::Borrowed(text);
    for (patterns, replacement) in [(&*ASR_PROMPT_LEAK_PATTERNS, " "), (&*FILLER_PATTERNS, "")] {
        for pattern in patterns {
            if let Cow::Owned(updated) = pattern.replace_all(&filtered, replacement) {
                filtered = Cow::Owned(updated);
            }
        }
    }

    collapse_stutters(&filtered)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_vocabulary_corrections_cover_supported_matching_behavior() {
        let cases = [
            (
                "exact matches",
                "hello world",
                vec!["Hello", "World"],
                "Hello World",
            ),
            (
                "fuzzy matches",
                "helo wrold",
                vec!["hello", "world"],
                "hello world",
            ),
            (
                "no configured vocabulary",
                "hello world",
                vec![],
                "hello world",
            ),
            (
                "two-word pronunciation",
                "il cui nome è Charge B, che permette",
                vec!["ChargeBee"],
                "il cui nome è ChargeBee, che permette",
            ),
            (
                "three-word pronunciation",
                "use Chat G P T for this",
                vec!["ChatGPT"],
                "use ChatGPT for this",
            ),
            (
                "longest n-gram wins",
                "Open AI GPT model",
                vec!["OpenAI", "GPT"],
                "OpenAI GPT model",
            ),
            (
                "uppercase pronunciation",
                "CHARGE B is great",
                vec!["ChargeBee"],
                "CHARGEBEE is great",
            ),
            (
                "punctuation around a pronunciation",
                "!charge b?",
                vec!["ChargeBee"],
                "!ChargeBee?",
            ),
            ("curly quotes", "“hello”", vec!["Hello"], "“Hello”"),
            (
                "emoji around a pronunciation",
                "👋charge b🚀",
                vec!["ChargeBee"],
                "👋ChargeBee🚀",
            ),
            (
                "spaces in custom term",
                "using Mac Book Pro",
                vec!["MacBook Pro"],
                "using MacBook Pro",
            ),
            (
                "trailing number is not duplicated",
                "use GPT4 for this",
                vec!["GPT-4"],
                "use GPT-4 for this",
            ),
        ];

        for (name, text, custom_words, expected) in cases {
            let custom_words = custom_words
                .into_iter()
                .map(String::from)
                .collect::<Vec<_>>();
            assert_eq!(
                apply_custom_words(text, &custom_words, 0.5),
                expected,
                "case: {name}"
            );
        }
    }

    #[test]
    fn custom_word_pruning_preserves_score_boundaries_and_tie_order() {
        for (text, terms, threshold, expected) in [
            ("smyth", vec!["Smith", "SMITH"], 0.18, "Smith"),
            ("xithub", vec!["GitHub", "BitHub"], 0.18, "GitHub"),
            ("xithub", vec!["GitHub"], 1.0 / 6.0, "xithub"),
            ("9abc", vec!["0abc"], 0.18, "0abc"),
            ("malaga", vec!["Málaga"], 0.18, "Málaga"),
            ("ai", vec!["", "  ", "AI"], 0.18, "AI"),
        ] {
            let terms: Vec<_> = terms.into_iter().map(String::from).collect();
            assert_eq!(apply_custom_words(text, &terms, threshold), expected);
        }
    }

    #[test]
    fn transcription_filter_covers_supported_cleanup_behavior() {
        let cases = [
            (
                "filler words",
                "So um I was thinking uh about this",
                "So I was thinking about this",
            ),
            ("case-insensitive fillers", "UM this is UH a test", "this is a test"),
            (
                "punctuated fillers",
                "Well, um, I think, uh. that's right",
                "Well, I think, that's right",
            ),
            ("repeated whitespace", "Hello    world   test", "Hello world test"),
            ("outer whitespace", "  Hello world  ", "Hello world"),
            (
                "combined cleanup",
                "  Um, so I was, uh, thinking about this  ",
                "so I was, thinking about this",
            ),
            (
                "valid text",
                "This is a completely normal sentence.",
                "This is a completely normal sentence.",
            ),
            (
                "partial ASR prompt leak",
                "And right now my mortgage is like $1.3 million, $7. The speaker may be quiet, fast, or mumbled. If speech is present, transcribe the spoken words verbatim with normal punctuation. I've been working on this for a while now.",
                "And right now my mortgage is like $1.3 million, $7. I've been working on this for a while now.",
            ),
            (
                "full ASR prompt leak",
                "Before. Transcribe short desktop dictation accurately. The speaker may be quiet, fast, or mumbled. If speech is present, transcribe the spoken words verbatim with normal punctuation. Preserve spoken filler words and hesitation sounds such as um, uh, uhm, and uhh. After.",
                "Before. After.",
            ),
            (
                "long stutter",
                "w wh wh wh wh wh wh wh wh wh why",
                "w wh why",
            ),
            ("short-word stutter", "I I I I think so so so so", "I think so"),
            ("mixed-case stutter", "No NO no NO no", "No"),
            ("two repetitions are speech", "no no is fine", "no no is fine"),
            ("fillers and whitespace only", "\tuh,  UM.\n", ""),
            (
                "mixed whitespace and adjacent runs",
                "\tI i\nno\u{a0}No um, NO\twh wh wh  ",
                "I i no wh",
            ),
            (
                "stutters use the lowercase byte length",
                "K k K k É é É 猫 猫 猫 Σ σ Σ AΣ aς aς",
                "K É 猫 猫 猫 Σ AΣ aς aς",
            ),
        ];

        for (name, input, expected) in cases {
            assert_eq!(filter_transcription_output(input), expected, "case: {name}");
        }
    }
}
