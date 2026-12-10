mod desktop;
mod local_search;
mod network;
mod path;
mod recents;
mod search;

pub use self::desktop::scan_desktop;
pub use self::network::scan_network;
pub use self::path::{parse_hidden_file, scan_path};
pub use self::recents::{has_recents, scan_recents, uri_to_path};
#[cfg(test)]
pub(crate) use self::search::text_pdf;
pub use self::search::{PDF_EXTRACTOR, SearchOutcome, SearchQuery, scan_search};
