//! 字幕/音轨的语言标签。
//!
//! NAS 的 `12/2`、`10/x` 回包里，字幕条目的语言放在 `tags.language`（ffprobe 风格，
//! 例如 `chi` / `eng` / `jpn`），没有现成的中文名。以前只看顶层的
//! `label/name/title/language`，全都没有就退化成「字幕 1、字幕 2」，
//! 于是一个片子里五条字幕全是「字幕一、字幕二」——看不出哪条是中文。

/// ISO 639-2/B、639-2/T、639-1 混着来，这里把它们归一到中文名。
/// 覆盖常见的就够了，查不到就原样显示代码（`UND` 之类）而不是丢掉。
pub fn zh_name(code: &str) -> Option<&'static str> {
    let c = code.trim().to_ascii_lowercase();
    let c = c.split(['-', '_']).next().unwrap_or("");
    Some(match c {
        "zh" | "chi" | "zho" | "chs" | "cht" | "cmn" | "yue" => "中文",
        "en" | "eng" => "英文",
        "ja" | "jpn" => "日语",
        "ko" | "kor" => "韩语",
        "fr" | "fre" | "fra" => "法语",
        "de" | "ger" | "deu" => "德语",
        "es" | "spa" => "西班牙语",
        "ru" | "rus" => "俄语",
        "it" | "ita" => "意大利语",
        "pt" | "por" => "葡萄牙语",
        "ar" | "ara" => "阿拉伯语",
        "th" | "tha" => "泰语",
        "vi" | "vie" => "越南语",
        "id" | "ind" => "印尼语",
        "ms" | "may" | "msa" => "马来语",
        "hi" | "hin" => "印地语",
        "tr" | "tur" => "土耳其语",
        "pl" | "pol" => "波兰语",
        "nl" | "dut" | "nld" => "荷兰语",
        "sv" | "swe" => "瑞典语",
        "da" | "dan" => "丹麦语",
        "no" | "nor" | "nb" | "nn" => "挪威语",
        "fi" | "fin" => "芬兰语",
        "cs" | "cze" | "ces" => "捷克语",
        "sk" | "slo" | "slk" => "斯洛伐克语",
        "hu" | "hun" => "匈牙利语",
        "el" | "gre" | "ell" => "希腊语",
        "he" | "heb" => "希伯来语",
        "uk" | "ukr" => "乌克兰语",
        "ro" | "rum" | "ron" => "罗马尼亚语",
        "bg" | "bul" => "保加利亚语",
        "sr" | "srp" => "塞尔维亚语",
        "hr" | "hrv" => "克罗地亚语",
        "sl" | "slv" => "斯洛文尼亚语",
        "et" | "est" => "爱沙尼亚语",
        "lv" | "lav" => "拉脱维亚语",
        "lt" | "lit" => "立陶宛语",
        "ca" | "cat" => "加泰罗尼亚语",
        "eu" | "baq" | "eus" => "巴斯克语",
        "gl" | "glg" => "加利西亚语",
        "tl" | "tgl" | "fil" => "菲律宾语",
        "bn" | "ben" => "孟加拉语",
        "ta" | "tam" => "泰米尔语",
        "te" | "tel" => "泰卢固语",
        "ml" | "mal" => "马拉雅拉姆语",
        "kn" | "kan" => "卡纳达语",
        "mr" | "mar" => "马拉地语",
        "gu" | "guj" => "古吉拉特语",
        "pa" | "pan" => "旁遮普语",
        "ur" | "urd" => "乌尔都语",
        "fa" | "per" | "fas" => "波斯语",
        "sw" | "swa" => "斯瓦希里语",
        "af" | "afr" => "南非荷兰语",
        "am" | "amh" => "阿姆哈拉语",
        "zu" | "zul" => "祖鲁语",
        "la" | "lat" => "拉丁语",
        "und" | "" => return None,
        _ => return None,
    })
}

/// 同名条目去重：第二条「中文」变成「中文 2」，否则列表里看不出区别。
pub fn dedupe(label: String, used: &mut Vec<String>) -> String {
    if !used.iter().any(|u| u == &label) {
        used.push(label.clone());
        return label;
    }
    let mut n = 2;
    loop {
        let cand = format!("{label} {n}");
        if !used.iter().any(|u| u == &cand) {
            used.push(cand.clone());
            return cand;
        }
        n += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_codes() {
        assert_eq!(zh_name("chi"), Some("中文"));
        assert_eq!(zh_name("eng"), Some("英文"));
        assert_eq!(zh_name("jpn"), Some("日语"));
        assert_eq!(zh_name("eng"), zh_name("en"));
        // 带地区后缀也要认
        assert_eq!(zh_name("zh-CN"), Some("中文"));
        assert_eq!(zh_name("pt_BR"), Some("葡萄牙语"));
        // 认不出来返回 None，由调用方回落
        assert_eq!(zh_name("xyz"), None);
        assert_eq!(zh_name("und"), None);
    }

    #[test]
    fn dedupe_appends_counter() {
        let mut used = Vec::new();
        assert_eq!(dedupe("中文".into(), &mut used), "中文");
        assert_eq!(dedupe("中文".into(), &mut used), "中文 2");
        assert_eq!(dedupe("中文".into(), &mut used), "中文 3");
        assert_eq!(dedupe("英文".into(), &mut used), "英文");
    }
}
