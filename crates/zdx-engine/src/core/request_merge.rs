//! How a thread's usage events become model requests.
//!
//! A provider can report one request's usage in several events (a prompt
//! event, output ticks, a timing-only terminal event), and one event is not
//! one request. The trajectory and the usage index both merge them with this
//! one rule, so a request found in one is the same request in the other.
//!
//! - A request ends at a terminal fragment (one with timing), at a new user
//!   message that starts a turn (a steer does not), and at a tool call.
//! - A new prompt-bearing fragment that is not terminal ends a pending request
//!   that already has a prompt: the provider started another request.
//! - A request's `sequence` is the index of its first fragment with counts.

/// The request being merged from fragments.
pub(crate) trait PendingRequest: Default {
    /// The request has prompt tokens (uncached input, cache read, or write).
    fn has_input(&self) -> bool;
}

/// Whether a usage fragment ends its request: it carries the request's
/// timing (`timed`: a duration or a time to first token), or both of its
/// wall-clock boundaries.
pub(crate) fn is_terminal(timed: bool, started_at: bool, completed_at: bool) -> bool {
    timed || (started_at && completed_at)
}

/// Whether a usage fragment carries prompt tokens.
pub(crate) fn is_input_bearing(input: u64, cache_read: u64, cache_write: u64) -> bool {
    input > 0 || cache_read > 0 || cache_write > 0
}

/// Merges fragments into requests, in thread order.
pub(crate) struct RequestMerge<P> {
    pending: Option<P>,
}

impl<P: PendingRequest> Default for RequestMerge<P> {
    fn default() -> Self {
        Self { pending: None }
    }
}

impl<P: PendingRequest> RequestMerge<P> {
    /// Adds one usage fragment with `merge`. Returns the requests it ended,
    /// in order: a pending request this fragment does not belong to, then
    /// this fragment's request when the fragment is terminal.
    pub(crate) fn usage(
        &mut self,
        terminal: bool,
        input_bearing: bool,
        merge: impl FnOnce(&mut P),
    ) -> [Option<P>; 2] {
        let before = if !terminal
            && input_bearing
            && self.pending.as_ref().is_some_and(PendingRequest::has_input)
        {
            self.pending.take()
        } else {
            None
        };
        merge(self.pending.get_or_insert_with(P::default));
        let after = if terminal { self.pending.take() } else { None };
        [before, after]
    }

    /// A turn-starting user message or a tool call: ends a pending request.
    pub(crate) fn boundary(&mut self) -> Option<P> {
        self.pending.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default, Debug, PartialEq)]
    struct Pending {
        input: u64,
        output: u64,
        fragments: usize,
    }

    impl PendingRequest for Pending {
        fn has_input(&self) -> bool {
            self.input > 0
        }
    }

    fn feed(
        merge: &mut RequestMerge<Pending>,
        input: u64,
        output: u64,
        terminal: bool,
    ) -> Vec<Pending> {
        merge
            .usage(terminal, input > 0, |p| {
                p.input += input;
                p.output += output;
                p.fragments += 1;
            })
            .into_iter()
            .flatten()
            .collect()
    }

    #[test]
    fn fragments_of_one_request_merge_and_a_new_prompt_starts_another() {
        let mut merge = RequestMerge::default();
        assert!(feed(&mut merge, 100, 0, false).is_empty());
        assert!(feed(&mut merge, 0, 5, false).is_empty());
        // Terminal timing-only fragment closes the first request.
        let done = feed(&mut merge, 0, 0, true);
        assert_eq!(
            done,
            vec![Pending {
                input: 100,
                output: 5,
                fragments: 3
            }]
        );

        assert!(feed(&mut merge, 50, 1, false).is_empty());
        // A second prompt without timing between them: two requests.
        let done = feed(&mut merge, 70, 0, false);
        assert_eq!(
            done,
            vec![Pending {
                input: 50,
                output: 1,
                fragments: 1
            }]
        );
        assert_eq!(
            merge.boundary(),
            Some(Pending {
                input: 70,
                output: 0,
                fragments: 1
            })
        );
        assert_eq!(merge.boundary(), None);
    }

    #[test]
    fn terminal_prompt_merges_first_then_closes() {
        let mut merge = RequestMerge::default();
        feed(&mut merge, 10, 0, false);
        // A terminal prompt-bearing fragment joins the pending request.
        let done = feed(&mut merge, 20, 3, true);
        assert_eq!(
            done,
            vec![Pending {
                input: 30,
                output: 3,
                fragments: 2
            }]
        );
    }
}
