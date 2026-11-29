use thiserror::Error;

use ouroboroswm_core::TreeError;
use ouroboroswm_inspect::InspectError;

#[derive(Debug, Error)]
pub enum ShellError {
    #[error(transparent)]
    Tree(#[from] TreeError),
    #[error(transparent)]
    Inspect(#[from] InspectError),
}
