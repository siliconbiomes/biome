use biome_core::BiomeSearchHit;
use std::collections::HashSet;

const MAX_LEXICAL_INPUT_BYTES: usize = 16_384;
const MAX_LEXICAL_QUERY_BYTES: usize = 2_048;
const MAX_LEXICAL_TERMS: usize = 512;

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    biome_core::truncate_utf8_prefix(s, max_bytes)
}

pub trait LexicalScorer: Send + Sync {
    fn backend_name(&self) -> &'static str;
    fn score(&self, query: &str, title: &str, snippet: &str, tags: &[String]) -> f64;
    fn score_hits(&self, query: &str, hits: &[BiomeSearchHit]) -> Vec<f64> {
        let q = truncate_utf8(query, MAX_LEXICAL_QUERY_BYTES);
        hits.iter().map(|h| self.score(q, &h.title, &h.snippet, &h.tags)).collect()
    }
}

pub struct UnicodeLexicalScorer;

fn is_cjk_char(c: char) -> bool {
    matches!(
        c as u32,
        0x3040..=0x30FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
    )
}

pub fn tokenize_unicode_terms(text: &str) -> HashSet<String> {
    let bounded = truncate_utf8(text, MAX_LEXICAL_INPUT_BYTES);
    let mut terms = HashSet::new();
    let mut word = String::new();
    let mut cjk_run: Vec<char> = Vec::new();

    let flush_word = |w: &mut String, out: &mut HashSet<String>| {
        if !w.is_empty() {
            let t = std::mem::take(w);
            if t.chars().count() >= 2 && out.len() < MAX_LEXICAL_TERMS {
                out.insert(t);
            }
        }
    };
    let flush_cjk = |run: &mut Vec<char>, out: &mut HashSet<String>| {
        if run.len() == 1 {
            if out.len() < MAX_LEXICAL_TERMS {
                out.insert(run[0].to_string());
            }
        } else if run.len() >= 2 {
            for win in run.windows(2) {
                if out.len() >= MAX_LEXICAL_TERMS {
                    break;
                }
                let mut gram = String::with_capacity(8);
                gram.push(win[0]);
                gram.push(win[1]);
                out.insert(gram);
            }
        }
        run.clear();
    };

    for ch in bounded.chars() {
        if terms.len() >= MAX_LEXICAL_TERMS {
            break;
        }
        if is_cjk_char(ch) {
            flush_word(&mut word, &mut terms);
            cjk_run.push(ch);
        } else if ch.is_alphanumeric() || ch == '_' || ch == '-' {
            flush_cjk(&mut cjk_run, &mut terms);
            for lc in ch.to_lowercase() {
                word.push(lc);
            }
        } else {
            flush_word(&mut word, &mut terms);
            flush_cjk(&mut cjk_run, &mut terms);
        }
    }
    flush_word(&mut word, &mut terms);
    flush_cjk(&mut cjk_run, &mut terms);
    terms
}

fn score_prepared(q_trim: &str, q_terms: &HashSet<String>, title: &str, snippet: &str, tags: &[String]) -> f64 {
    if q_trim.is_empty() {
        return 0.0;
    }
    let mut bounded_tags = String::new();
    for tag in tags {
        if !bounded_tags.is_empty() {
            if bounded_tags.len() >= MAX_LEXICAL_INPUT_BYTES { break; }
            bounded_tags.push(' ');
        }
        let rem = MAX_LEXICAL_INPUT_BYTES.saturating_sub(bounded_tags.len());
        if rem == 0 { break; }
        bounded_tags.push_str(truncate_utf8(tag, rem));
    }
    let bounded_title = truncate_utf8(title, MAX_LEXICAL_INPUT_BYTES);
    let doc_lower = format!("{} {} {}", bounded_title, bounded_tags, truncate_utf8(snippet, MAX_LEXICAL_INPUT_BYTES)).to_lowercase();
    let exact_phrase_hit = doc_lower.contains(q_trim);

    if q_terms.is_empty() {
        return if exact_phrase_hit { 1.0 } else { 0.0 };
    }
    let mut title_terms = tokenize_unicode_terms(bounded_title);
    title_terms.extend(tokenize_unicode_terms(&bounded_tags));
    let snippet_terms = tokenize_unicode_terms(snippet);

    let mut matched_weight = 0.0_f64;
    for term in q_terms {
        if title_terms.contains(term) {
            matched_weight += 1.0;
        } else if snippet_terms.contains(term) {
            matched_weight += 0.75;
        }
    }
    let coverage = (matched_weight / (q_terms.len() as f64)).clamp(0.0, 1.0);
    if exact_phrase_hit {
        (coverage * 0.65 + 0.35).clamp(0.0, 1.0)
    } else {
        coverage
    }
}

impl LexicalScorer for UnicodeLexicalScorer {
    fn backend_name(&self) -> &'static str {
        "unicode_lexical"
    }

    fn score(&self, query: &str, title: &str, snippet: &str, tags: &[String]) -> f64 {
        let q_trim = truncate_utf8(query, MAX_LEXICAL_QUERY_BYTES).trim().to_lowercase();
        let q_terms = tokenize_unicode_terms(&q_trim);
        score_prepared(&q_trim, &q_terms, title, snippet, tags)
    }

    fn score_hits(&self, query: &str, hits: &[BiomeSearchHit]) -> Vec<f64> {
        let q_trim = truncate_utf8(query, MAX_LEXICAL_QUERY_BYTES).trim().to_lowercase();
        let q_terms = tokenize_unicode_terms(&q_trim);
        hits.iter().map(|h| score_prepared(&q_trim, &q_terms, &h.title, &h.snippet, &h.tags)).collect()
    }
}

pub fn blend_hybrid_score(semantic_score: f64, lexical_score: f64) -> f64 {
    let sem = if semantic_score.is_finite() { semantic_score.clamp(-1.0, 1.0) } else { 0.0 };
    let lex = if lexical_score.is_finite() { lexical_score.clamp(0.0, 1.0) } else { 0.0 };
    sem * 0.72 + lex * 0.28
}

pub fn rerank_hybrid_hits(
    mut hits: Vec<BiomeSearchHit>,
    query: &str,
    scorer: &dyn LexicalScorer,
    limit: usize,
) -> Vec<BiomeSearchHit> {
    let lex_scores = scorer.score_hits(query, &hits);
    for (hit, lex) in hits.iter_mut().zip(lex_scores) {
        hit.score = blend_hybrid_score(hit.score, lex);
    }
    hits.sort_by(|a, b| b.score.total_cmp(&a.score));
    hits.truncate(limit);
    hits
}
