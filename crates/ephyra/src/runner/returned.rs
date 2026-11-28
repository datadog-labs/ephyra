// Unless explicitly stated otherwise all files in this repository are licensed under the MIT License.
// This product includes software developed at Datadog (https://www.datadoghq.com/) Copyright 2026-Present Datadog, Inc.

//! What `#[ephyra::test(search = ...)]` does with the value its search
//! returns. Only the macro's expansion uses this module.

use std::fmt::Debug;

/// The search's return value. Starting at `&&&Returned(value)`, method
/// lookup drops one reference at a time until an implementation applies.
pub struct Returned<O>(pub O);

/// Recognize a `Result` without requiring other return types to opt in.
pub trait SearchResult {
    /// The message of an `Err`, with details when the error implements `Debug`.
    fn __ephyra_search_error(&self) -> Option<String>;
}

impl<T, E: Debug> SearchResult for &&Returned<Result<T, E>> {
    fn __ephyra_search_error(&self) -> Option<String> {
        self.0.as_ref().err().map(|error| format!("the search returned an error: {error:?}"))
    }
}

impl<T, E> SearchResult for &Returned<Result<T, E>> {
    fn __ephyra_search_error(&self) -> Option<String> {
        self.0.is_err().then(|| "the search returned an error".to_string())
    }
}

impl<O> SearchResult for Returned<O> {
    fn __ephyra_search_error(&self) -> Option<String> {
        None
    }
}
