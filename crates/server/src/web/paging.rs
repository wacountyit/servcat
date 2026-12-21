/// Links to the pages either side of the current one (`_pager.html`).
pub struct Pager {
    pub page: i64,
    pub total_pages: i64,
    pub prev_link: Option<String>,
    pub next_link: Option<String>,
}

impl Pager {
    /// `filters` is the rest of the query string, already encoded. `page`
    /// is 1-based, and brought back in range if the list has since shrunk.
    pub fn new(path: &str, filters: &str, page: Option<i64>, total: i64, page_size: i64) -> Self {
        let total_pages = ((total.max(0) + page_size - 1) / page_size).max(1);
        let page = page.unwrap_or(1).clamp(1, total_pages);
        let link = |page: i64| match filters {
            "" => format!("{path}?page={page}"),
            _ => format!("{path}?{filters}&page={page}"),
        };
        Pager {
            page,
            total_pages,
            prev_link: (page > 1).then(|| link(page - 1)),
            next_link: (page < total_pages).then(|| link(page + 1)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_keep_filters_and_stay_in_range() {
        let pager = Pager::new("/x", "q=a", Some(2), 45, 20);
        assert_eq!(pager.total_pages, 3);
        assert_eq!(pager.prev_link.as_deref(), Some("/x?q=a&page=1"));
        assert_eq!(pager.next_link.as_deref(), Some("/x?q=a&page=3"));
        let pager = Pager::new("/x", "", Some(9), 20, 20);
        assert_eq!((pager.page, pager.total_pages), (1, 1));
        assert!(pager.prev_link.is_none() && pager.next_link.is_none());
        assert_eq!(Pager::new("/x", "", Some(i64::MIN), 0, 20).page, 1);
    }
}
