use heyosync_core::BrandSlug;

/// 根据 SSDP manufacturer / friendlyName 或 ADB ro.product.brand 归一化匹配品牌矢量标识
pub fn match_brand(raw: &str) -> BrandSlug {
    let s = raw.to_ascii_lowercase();
    if s.contains("xiaomi")
        || s.contains("redmi")
        || s.contains("mitv")
        || s.contains("mi tv")
        || s.contains("mibox")
        || s.contains("小米")
        || s.contains("红米")
    {
        BrandSlug::Xiaomi
    } else if s.contains("sony") || s.contains("bravia") || s.contains("索尼") {
        BrandSlug::Sony
    } else if s.contains("hisense") || s.contains("vidda") || s.contains("海信") {
        BrandSlug::Hisense
    } else if is_lg_device(&s) {
        BrandSlug::Lg
    } else if s.contains("tcl")
        || s.contains("ffalcon")
        || s.contains("雷鸟")
        || s.contains("thunderbird")
    {
        BrandSlug::Tcl
    } else if s.contains("samsung") || s.contains("tizen") || s.contains("三星") {
        BrandSlug::Samsung
    } else if s.contains("skyworth") || s.contains("coocaa") || s.contains("创维") || s.contains("酷开") {
        BrandSlug::Skyworth
    } else if s.contains("honor") || s.contains("荣耀") {
        // 必须在「智慧屏」之前判断，避免「荣耀智慧屏」被误判为华为
        BrandSlug::Honor
    } else if s.contains("huawei") || s.contains("华为") || s.contains("智慧屏") {
        BrandSlug::Huawei
    } else if s.contains("philips") || s.contains("飞利浦") {
        BrandSlug::Philips
    } else if s.contains("panasonic") || s.contains("松下") {
        BrandSlug::Panasonic
    } else if s.contains("toshiba") || s.contains("regza") || s.contains("东芝") {
        BrandSlug::Toshiba
    } else if s.contains("sharp") || s.contains("夏普") {
        BrandSlug::Sharp
    } else if s.contains("konka") || s.contains("kktv") || s.contains("康佳") {
        BrandSlug::Konka
    } else if s.contains("changhong") || s.contains("长虹") {
        BrandSlug::Changhong
    } else if s.contains("xgimi") || s.contains("极米") {
        BrandSlug::Xgimi
    } else if s.contains("dangbei") || s.contains("当贝") {
        BrandSlug::Dangbei
    } else if s.contains("google") || s.contains("chromecast") {
        BrandSlug::GoogleTv
    } else if s.contains("apple") {
        BrandSlug::AppleTv
    } else {
        BrandSlug::Generic
    }
}

/// 严格按非字母数字边界匹配 LG / LGE 品牌缩写，避免误杀含 `lg` 子串的安卓盒子（如 DLG / Elgato）
fn is_lg_device(s: &str) -> bool {
    s.contains("webos")
        || s.split(|c: char| !c.is_ascii_alphanumeric())
            .any(|tok| tok == "lg" || tok == "lge")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brand_matching_covers_cn_and_global_tvs() {
        assert_eq!(match_brand("XiaoMi MiTV-MSSP3"), BrandSlug::Xiaomi);
        assert_eq!(match_brand("Sony BRAVIA XR-65X90L"), BrandSlug::Sony);
        assert_eq!(match_brand("Vidda NEW X85"), BrandSlug::Hisense);
        assert_eq!(match_brand("LGE webOS TV OLED65C4"), BrandSlug::Lg);
        assert_eq!(match_brand("FFALCON 鹤6 Pro"), BrandSlug::Tcl);
        assert_eq!(match_brand("Coocaa 75P31"), BrandSlug::Skyworth);
        assert_eq!(match_brand("Samsung QN90C Tizen"), BrandSlug::Samsung);
        assert_eq!(match_brand("荣耀智慧屏 X1"), BrandSlug::Honor);
        assert_eq!(match_brand("华为智慧屏 S3 Pro"), BrandSlug::Huawei);
        assert_eq!(match_brand("MiBox S 4K"), BrandSlug::Xiaomi);
        assert_eq!(match_brand("Unknown Box"), BrandSlug::Generic);
    }

    #[test]
    fn lg_word_boundary_avoids_false_positive_on_android_boxes() {
        assert_eq!(match_brand("[LG] webOS TV OLED55C3"), BrandSlug::Lg);
        assert_eq!(match_brand("LG-65G4"), BrandSlug::Lg);
        assert_eq!(match_brand("LGE Smart TV"), BrandSlug::Lg);
        assert_eq!(match_brand("Android Box DLG-800"), BrandSlug::Generic);
        assert_eq!(match_brand("Elgato Capture Hub"), BrandSlug::Generic);
    }
}
