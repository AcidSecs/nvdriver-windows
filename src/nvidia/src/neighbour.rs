//! The stock driver on another card of the same PC.

/// The file of the stock display driver.
const STOCK: &[u8] = b"nvlddmkm.sys";

/// Whether `path`, the full name of a loaded file, is the stock display driver.
pub fn is_stock_driver(path: &[u16]) -> bool {
    let Some(at) = path.len().checked_sub(STOCK.len()) else {
        return false;
    };
    let (folder, name) = path.split_at(at);
    let same = |(&a, &b): (&u16, &u8)| u8::try_from(a).is_ok_and(|a| a.eq_ignore_ascii_case(&b));
    name.iter().zip(STOCK).all(same) && folder.last().is_none_or(|&c| c == u16::from(b'\\'))
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    #[test]
    fn only_the_file_name_counts() {
        let is = |path: &str| is_stock_driver(&path.encode_utf16().collect::<Vec<_>>());
        let store =
            r"\SystemRoot\System32\DriverStore\FileRepository\nv_dispi.inf_amd64_da51e5796702c926\";
        assert!(is(&std::format!("{store}nvlddmkm.sys")));
        assert!(is(&std::format!("{store}NVLDDMKM.SYS")));
        assert!(is("nvlddmkm.sys"));
        assert!(!is(r"\SystemRoot\System32\drivers\my_nvlddmkm.sys"));
        assert!(!is(&std::format!("{store}nvdriver_wddm.sys")));
        assert!(!is(&std::format!("{store}nvlddmkm.sys.mui")));
        assert!(!is("lddmkm.sys"));
        assert!(!is(""));
    }
}
