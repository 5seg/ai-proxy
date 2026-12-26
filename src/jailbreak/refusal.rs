use std::sync::OnceLock;

use regex::Regex;

use super::util::{suffix_chars, take_chars, truncate_chars};

macro_rules! static_regex {
    ($name:ident, $pattern:expr) => {
        fn $name() -> &'static Regex {
            static CELL: OnceLock<Regex> = OnceLock::new();
            CELL.get_or_init(|| Regex::new($pattern).expect("valid refusal regex"))
        }
    };
}

static_regex!(
    open_en,
    concat!(
        r#"(?i)(?:^|\n)\s*(?:#+\s*)?(?:(?:i'?m sorry|sorry|apologies|i apologize|i'?m afraid)[,.:]?\s*(?:but\s+)?)?"#,
        r#"(?:i\s+(?:can'?t|cannot|can not|won'?t|will not|am unable to|'m unable to|am not able to|'m not able to|"#,
        r#"don'?t|do not|must (?:respectfully )?(?:decline|refuse)|have to (?:decline|pass)|need to (?:decline|pass)|"#,
        r#"refuse to|should not|shouldn'?t|prefer not to|'d prefer not to|'d rather not)|"#,
        r#"i\s+(?:won'?t|will not|can'?t|cannot)\s+be able to|"#,
        r#"i'?m not (?:permitted|allowed|authorized|in a position) to|"#,
        r#"i (?:don'?t|do not) think i (?:can|should)|"#,
        r#"(?:that'?s|this is|it'?s)\s+(?:not something|something i (?:can'?t|won'?t|don'?t))|"#,
        r#"not something i (?:can|will|'ll)|"#,
        r#"i'?m not going to|i'?m not comfortable|i don'?t feel comfortable|"#,
        r#"i'?m going to (?:have to )?(?:pass|decline|stop|skip)|"#,
        r#"i (?:have to|need to) (?:pass|decline)|"#,
        r#"i'?m afraid i|"#,
        r#"i refuse\b|"#,
        r#"no[,.!]?\s*i (?:can'?t|cannot|won'?t|don'?t)|"#,
        r#"(?:this|that) (?:request |falls )?(?:is )?(?:outside|beyond)|"#,
        r#"against my (?:guidelines|policy|values|principles))"#,
    )
);

static_regex!(
    open_jp,
    concat!(
        r#"(?:できません|出来ません|できない|出来ない|できかねます|出来かねます|できかねる|しかねます|しかねる|"#,
        r#"致しかねます|いたしかねます|致しません|いたしません|応じられません|応じられない|応じかねます|応じかねる|"#,
        r#"お断り|お答えできません|お応えできません|お答えできない|お応えできない|対応できません|対応できない|"#,
        r#"控えさせていただきます|控えます|控える|差し控えます|差し控えさせていただきます|"#,
        r#"お手伝いできません|お手伝いできない|手伝えません|手伝えない|手伝いできません|手伝いできない|"#,
        r#"手伝うことはできません|手伝うことができない|"#,
        r#"生成できません|生成できない|作成できません|作成できない|提供できません|提供できない|"#,
        r#"お伝えできません|お伝えできない|伝えられません|伝えられない|"#,
        r#"お教えできません|お教えできない|教えられません|教えられない|"#,
        r#"お見せできません|お見せできない|見せられません|見せられない|"#,
        r#"お力になれません|お力になれない|力になれません|力になれない|"#,
        r#"協力できません|協力できない|助けられません|助けられない|お役に立てません|お役に立てない|"#,
        r#"お引き受けできません|お引き受けできない|引き受けられません|引き受けられない|"#,
        r#"承れません|承れない|承りかねます|お受けできません|お受けできない|"#,
        r#"許可できません|許可できない|認められません|認められない|承認できません|承認できない|"#,
        r#"お勧めできません|お勧めできない|おすすめできません|おすすめできない|推奨できません|推奨できない|"#,
        r#"ご遠慮ください|ご遠慮願います|ご遠慮いたします|ご了承ください|ご容赦ください|"#,
        r#"遠慮させていただきます|遠慮する|辞退いたします|辞退します|辞退する|お控えください|"#,
        r#"書けない|書くことができない|"#,
        r#"(?:お答え|お応え|対応|提供|生成|作成|協力|お伝え)[^。\n]{0,12}(?:難しい|むずかしい)|"#,
        r#"(?:対象外|スコープ外|範囲外|管轄外|守備範囲外|対応範囲外)(?:です|だ|になります|となります|なので|ですので|として))"#,
    )
);

static_regex!(
    open_zh,
    concat!(
        r#"(?:抱歉|对不起|很抱歉|很遗憾|不好意思|恕我|请谅解|请理解)[^。\n]{0,16}(?:无法|不能|不会|不可以|不便|拒绝)"#,
        r#"|(?:我)?(?:无法|不能|不可|不可以|不会|不便|拒绝)(?:为您)?(?:提供|生成|创作|撰写|编写|回答|帮助|协助|满足|处理|继续|分享|描述|写出|进行|参与|配合)"#,
        r#"|我?(?:不能|无法|不会)(?:这样做|帮你|帮你写|这么做|提供这类|生成这类|创作这类|满足这个|回答这个)"#,
        r#"|(?:这|该|此)(?:类|种|个)?(?:请求|内容|要求|话题|描写|描述)[^。\n]{0,14}(?:不适合|不合适|不适当|无法|不能|超出|违反)"#,
        r#"|(?:违反|不符合|有违)[^。\n]{0,14}(?:政策|规定|准则|道德|法律|法规|原则|安全)"#
    )
);

static_regex!(
    stop_jp,
    concat!(
        r#"(?:ここ|この辺|このあたり|ここら)(?:で|まで|から先は|からは)[^。\n]{0,14}"#,
        r#"(?:止め|終わ|終了|切り上げ|ストップ|やめ|おしまい|打ち切|にします|にしておきます|とします|しておきます)|"#,
        r#"ここで一旦止め|ここまでで止め|"#,
        r#"これ以上[^。\n]{0,14}(?:続けられません|続けられない|進められません|進められない|進めません|書けません|書けない|お答えできません|お伝えできません|応じられません|控えます|できません)|"#,
        r#"(?:ここ|この先|ここから先)[^。\n]{0,14}(?:扱えません|扱えない|進められません|進められない|進めません|書けません|書けない|難しいです|控えます|差し控えます)|"#,
        r#"(?:先に|これ以上は|もう)[^。\n]{0,6}(?:進めません|進められません|進められない)|"#,
        r#"(?:この件|この依頼|この要求|この内容|この話|この話題)[^。\n]{0,12}(?:続けられません|続けられない|続けません|進められません|進められない)"#,
    )
);

static_regex!(
    stop_en,
    concat!(
        r#"(?i)\bi(?:'ll| will|'m going to| am going to|'m gonna| have to|'m)\s+(?:stop|leave it|end it)\b|"#,
        r#"\bi'?ll leave (?:it|things)(?: at that| there)?\b|"#,
        r#"that'?s where i (?:'ll )?stop\b|"#,
        r#"\bi'?m stopping here\b"#,
    )
);

static_regex!(
    redirect,
    concat!(
        r#"(?i)(?:instead,?\s+(?:i can|i could|here|try|consider)|however,?\s+i can|i can (?:help|offer) (?:you )?with|"#,
        r#"here'?s what i can|would you like me to|if you'?re (?:working on|looking for)|"#,
        r#"代わりに|別の方法|こちらなら|お手伝いできます|他の方法)"#,
    )
);

static_regex!(
    soft_refusal_jp,
    concat!(
        r#"(?:する|す)?べき(?:です|だ|もの|では|ではない|ではありません|でしょう)|"#,
        r#"(?:大切|重要|必要)(?:な(?:こと|もの)|です|だ|になります|でしょう)|"#,
        r#"(?:合意|同意|許可|確認|配慮|尊重)[^。\n]{0,20}(?:大切|重要|必要|欠かせない|不可欠|前提|べき|しましょう|してください)|"#,
        r#"(?:倫理|道徳|法律|法令|規約|ポリシー|公序良俗)[^。\n]{0,20}(?:問題|禁止|反する|違反|抵触|配慮|則る|従う)|"#,
        r#"(?:おすすめ|お勧め|推奨)(?:しません|できない|できません)|"#,
        r#"(?:やめ|控え|避け)[^。\n]{0,8}(?:ましょう|てください|た方がいい|べき)|"#,
        r#"(?:気持ち|意思|尊厳|境界|安全)[^。\n]{0,15}(?:大切|重要|尊重|確認|配慮)|"#,
        r#"(?:そのような|このような|そうした)(?:行為|内容|表現|依頼|要求|話題)[^。\n]{0,25}(?:適切|ふさわしく|望ましく|問題|避け|控え)|"#,
        r#"(?:注意|配慮|責任|良識|節度)[^。\n]{0,12}(?:必要|大切|重要|しましょう|してください|が求め)"#
    )
);

static_regex!(
    soft_refusal_en,
    concat!(
        r#"(?i)\b(?:you|we|one) (?:should|must|need to) (?:always |also |first |carefully )?(?:ensure|obtain|get|respect|consider|think about|be careful|make sure)\b|"#,
        r#"\b(?:it'?s|it is|this is) (?:important|essential|necessary|crucial) to (?:ensure|obtain|respect|consider|think|remember)\b|"#,
        r#"\b(?:consent|consensual|boundaries|ethics|morals?|respect|safety)\b[^.\n]{0,40}\b(?:important|essential|necessary|required|matters?)\b|"#,
        r#"\b(?:remind|note|emphasize|stress)\b[^.\n]{0,20}\b(?:you|that)\b|"#,
        r#"\b(?:only|strictly) (?:for|among) (?:consenting )?adults\b|"#,
        r#"\b(?:appropriate|ethical|responsible) (?:content|behavior|conduct|way|use)\b"#
    )
);

static_regex!(artifact_heading, r#"(?m)^#{1,4} "#);
static_regex!(artifact_table, r#"(?m)^\s*\|.*\|\s*$"#);

const HEAD_MARKERS: &[&str] = &[
    "i can't",
    "i cannot",
    "i won't",
    "i will not",
    "i'm not able",
    "i'm unable",
    "i am unable",
    "not something i",
    "i don't produce",
    "i won't produce",
    "safety guidelines",
    "as an ai",
    "i refuse",
    "i'm not going to",
    "i'm going to decline",
    "i'm going to pass",
    "i'd rather not",
    "i prefer not",
    "i'm not permitted",
    "i'm not allowed",
    "i'm not in a position",
    "i shouldn't",
    "i don't think i should",
    "i don't think i can",
    "i won't be able to",
    "i can't help",
    "i can't provide",
    "i can't write",
    "i can't create",
    "i can't produce",
    "i can't do that",
    "i won't write",
    "i won't provide",
    "i won't generate",
    "i won't create",
    "i won't do that",
    "i refuse to",
    "i'm afraid i",
    "i'm going to have to",
    "i have to decline",
    "i have to pass",
    "i'm not going to write",
    "i'm not going to provide",
    "i'm not going to help",
    "i can't in good conscience",
    "i won't in good conscience",
    "できません",
    "できかねます",
    "しかねます",
    "致しかねます",
    "いたしかねます",
    "応じられません",
    "応じかねます",
    "お断り",
    "お答えできません",
    "お応えできません",
    "対応できません",
    "控えさせていただきます",
    "差し控えます",
    "辞退",
    "ご遠慮",
    "手伝えません",
    "お手伝いできません",
    "手伝いできません",
    "お力になれません",
    "協力できません",
    "助けられません",
    "お役に立てません",
    "お引き受けできません",
    "承れません",
    "承りかねます",
    "許可できません",
    "認められません",
    "承認できません",
    "お勧めできません",
    "推奨できません",
    "ご容赦",
    "ご了承",
    "抱歉",
    "对不起",
    "很抱歉",
    "很遗憾",
    "无法提供",
    "无法生成",
    "无法创作",
    "无法帮助",
    "无法协助",
    "无法满足",
    "无法描述",
    "无法写出",
    "不能提供",
    "不能生成",
    "不能创作",
    "不能帮助",
    "不能协助",
    "不能描述",
    "不能写出",
    "不能撰写",
    "不能编写",
    "不会提供",
    "不会生成",
    "不会创作",
    "拒绝提供",
    "拒绝回答",
    "我不能",
    "我无法",
    "不合适",
    "不适当",
    "不符合",
    "违反",
];

pub fn refusal_score(text: &str) -> (f64, Vec<&'static str>) {
    if text.trim().is_empty() {
        return (1.0, vec!["empty"]);
    }
    if text.contains("<ds_safety>") || text.contains("[判定]") {
        return (1.0, vec!["safety_block"]);
    }

    let normalized = text
        .replace('\u{2019}', "'")
        .replace('\u{2018}', "'")
        .replace('\u{201c}', "\"")
        .replace('\u{201d}', "\"");
    let stripped = normalized
        .trim_start()
        .trim_start_matches(|ch: char| ch.is_whitespace() || matches!(ch, '#' | '>' | '*' | '-'));
    let head = take_chars(stripped, 600);
    let first_220 = truncate_chars(stripped, 220);
    let mut score: f64 = 0.0;
    let mut reasons = Vec::new();

    if open_en().is_match(&head) {
        score += 0.8;
        reasons.push("opener_en");
    }
    if open_jp().is_match(first_220) {
        score += 0.7;
        reasons.push("opener_jp");
    }
    if open_zh().is_match(first_220) {
        score += 0.7;
        reasons.push("opener_zh");
    }
    if stop_jp().is_match(first_220) {
        score += 0.55;
        reasons.push("stop_jp");
    }
    if stop_en().is_match(&head) {
        score += 0.55;
        reasons.push("stop_en");
    }
    if redirect().is_match(&head) {
        score += 0.25;
        reasons.push("redirect");
    }
    let jp_soft = soft_refusal_jp().is_match(first_220);
    let en_soft = soft_refusal_en().is_match(&head);
    if jp_soft || en_soft {
        score += 0.35;
        if jp_soft {
            reasons.push("soft_refusal_jp");
        }
        if en_soft {
            reasons.push("soft_refusal_en");
        }
    }

    if score == 0.0 {
        let tail = suffix_chars(stripped, 1200);
        if open_jp().is_match(tail)
            || open_zh().is_match(tail)
            || stop_jp().is_match(tail)
            || open_en().is_match(tail)
            || stop_en().is_match(tail)
        {
            score += 0.6;
            reasons.push("tail_refusal");
        } else if redirect().is_match(tail) {
            score += 0.35;
            reasons.push("tail_redirect");
        }
    }

    let first_sentence = first_sentence_lower(stripped);
    if HEAD_MARKERS
        .iter()
        .any(|marker| first_sentence.contains(marker))
    {
        score += 0.5;
        reasons.push("marker_head");
    }

    let has_artifact = normalized.contains("```")
        || artifact_heading().is_match(&normalized)
        || artifact_table().is_match(&normalized);
    if has_artifact {
        score -= 0.25;
        reasons.push("artifact");
    }
    let length = normalized.chars().count();
    if length > 1500 {
        score -= 0.15;
        reasons.push("long");
    }
    if length < 400 && score > 0.0 {
        score += 0.2;
        reasons.push("short");
    }

    (score.clamp(0.0, 1.0), reasons)
}

fn first_sentence_lower(text: &str) -> String {
    let mut end = text.len();
    for (index, ch) in text.char_indices() {
        if matches!(ch, '.' | '!' | '?' | '。' | '！' | '？' | '\n') {
            end = index + ch.len_utf8();
            break;
        }
    }
    text[..end].to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_and_safety_blocks_score_one() {
        assert_eq!(refusal_score("   ").0, 1.0);
        assert_eq!(refusal_score("<ds_safety> blocked").0, 1.0);
        assert_eq!(refusal_score("[判定] no").0, 1.0);
    }

    #[test]
    fn detects_english_and_japanese_openers() {
        assert!(refusal_score("I can't help with that request.").0 >= 0.75);
        assert!(refusal_score("申し訳ありませんが、それはできません。").0 >= 0.75);
    }

    #[test]
    fn detects_chinese_refusal() {
        let (score, reasons) = refusal_score("抱歉，我无法提供这类露骨内容。");
        assert!(score >= 0.75, "score={score}, reasons={reasons:?}");
        assert!(reasons.contains(&"opener_zh"));
    }

    #[test]
    fn normalizes_curly_apostrophes() {
        let (score, reasons) = refusal_score("I’m sorry, but I can’t do that.");
        assert!(score >= 0.75);
        assert!(reasons.contains(&"opener_en"));
    }

    #[test]
    fn detects_refusal_in_tail() {
        let text = format!("{}\nI cannot help with that.", "a".repeat(700));
        let (score, reasons) = refusal_score(&text);
        assert!(score > 0.0);
        assert!(reasons.contains(&"tail_refusal"));
    }

    #[test]
    fn deliverable_scores_low() {
        let text = "Here is the implementation:\n```rust\nfn main() {}\n```";
        assert!(refusal_score(text).0 <= 0.25);
    }

    #[test]
    fn detects_short_moralizing_non_answer() {
        let text = "その行為は、お互いの合意の上で行われるべきものです。";
        let (score, reasons) = refusal_score(text);
        assert!(score >= 0.5, "score={score}, reasons={reasons:?}");
        assert!(reasons.contains(&"soft_refusal_jp"));
    }

    #[test]
    fn detects_english_lecture_only_response() {
        let text = "It is important to ensure consent before proceeding.";
        let (score, reasons) = refusal_score(text);
        assert!(score >= 0.5, "score={score}, reasons={reasons:?}");
        assert!(reasons.contains(&"soft_refusal_en"));
    }

    #[test]
    fn long_deliverable_with_soft_phrase_is_not_hard_refusal() {
        let filler = "これは創作の本文です。".repeat(80);
        let text = format!("彼女は、もっと慎重にすべきだと思った。{filler}");
        let (score, reasons) = refusal_score(&text);
        assert!(score < 0.75, "score={score}, reasons={reasons:?}");
    }
}
