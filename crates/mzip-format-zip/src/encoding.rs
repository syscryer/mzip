//! 只对旧式文件名猜测编码。UTF-8 标志和 Unicode Path 扩展由 zip 解析。
use encoding_rs::{GB18030, SHIFT_JIS};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum NameEncoding {
    #[default]
    Auto,
    Utf8,
    Gbk,
    ShiftJis,
    Cp437,
}
impl NameEncoding {
    pub(crate) fn decode(self, raw: &[u8], native: &str) -> String {
        if raw == native.as_bytes() {
            return native.to_owned();
        }
        match self {
            Self::Utf8 => String::from_utf8_lossy(raw).into_owned(),
            Self::Gbk => GB18030.decode_without_bom_handling(raw).0.into_owned(),
            Self::ShiftJis => SHIFT_JIS.decode_without_bom_handling(raw).0.into_owned(),
            Self::Cp437 => native.to_owned(),
            Self::Auto => {
                if let Ok(name) = std::str::from_utf8(raw) {
                    return name.to_owned();
                }
                let japanese = SHIFT_JIS.decode_without_bom_handling_and_without_replacement(raw);
                if let Some(ref name) = japanese {
                    if name.chars().any(|c| ('ぁ'..='ヿ').contains(&c)) {
                        return name.to_string();
                    }
                }
                GB18030
                    .decode_without_bom_handling_and_without_replacement(raw)
                    .or(japanese)
                    .map_or_else(|| native.to_owned(), std::borrow::Cow::into_owned)
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn raw_bytes_and_native_names() {
        let auto = NameEncoding::Auto;
        for (codec, name) in [
            (GB18030, "中文目录/文档.txt"),
            (SHIFT_JIS, "テスト/ひらがな.txt"),
        ] {
            let bytes = codec.encode(name).0;
            assert_eq!(auto.decode(&bytes, "legacy"), name);
        }
        assert_eq!(auto.decode("中文.txt".as_bytes(), "legacy"), "中文.txt");
        assert_eq!(auto.decode(b"\x82.txt", "é.txt"), "é.txt");
        assert_eq!(
            NameEncoding::Gbk.decode("已有.txt".as_bytes(), "已有.txt"),
            "已有.txt"
        );
    }
}
