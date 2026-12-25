mod desktop;
mod document;
mod filter;
mod index_memory;
mod local_search;
mod matching_line;
mod network;
mod path;
mod recents;
mod search;
mod search_feed;
mod tree_index;

pub use self::desktop::scan_desktop;
#[cfg(test)]
pub(crate) use self::index_memory::index_memory_limit;
pub use self::index_memory::set_index_memory;
pub use self::local_search::set_use_desktop_index;
pub use self::matching_line::MatchingLine;
pub use self::network::scan_network;
pub use self::path::{parse_hidden_file, scan_path};
pub use self::recents::{has_recents, scan_recents, uri_to_path};
pub(crate) use self::search::find_program;
pub use self::search::{
    EntryFacts, PDF_EXTRACTOR, SearchOutcome, SearchProgress, SearchQuery, scan_search,
    scan_search_contents,
};
#[cfg(test)]
pub(crate) use self::search::{text_pdf, throttle::SearchHold};
pub(crate) use self::search_feed::{FoundBy, MAX_SEARCH_RESULTS, SearchFeed};
pub use self::tree_index::TreeIndex;
