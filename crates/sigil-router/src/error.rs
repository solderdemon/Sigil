#[derive(Debug, thiserror::Error)]
pub enum RouteError {
    #[error("grid too large: {cells} cells (limit {limit})")]
    GridTooLarge { cells: usize, limit: usize },
    #[error("invalid board: {0}")]
    InvalidBoard(String),
    #[error("solver backend error: {0}")]
    Backend(String),
}
