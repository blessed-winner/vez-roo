//! Immutable checkpoint chains let a worker share a snapshot without copying
//! the entire prefix. SQLite stores each checkpoint as one indexed row.
use super::{Arc, Block};

#[derive(Clone, Default)]
pub(super) struct Coverage {
    tail: Option<Arc<Link>>,
}

struct Link {
    block: Block,
    previous: Option<Arc<Link>>,
    count: u64,
    bytes: u64,
}

impl Drop for Link {
    fn drop(&mut self) {
        // Drop unique links iteratively, even for very large downloads.
        let mut previous = self.previous.take();
        while let Some(link) = previous {
            let Ok(mut owned) = Arc::try_unwrap(link) else {
                break;
            };
            previous = owned.previous.take();
        }
    }
}

impl Coverage {
    pub(super) fn count(&self) -> u64 {
        self.tail.as_ref().map_or(0, |link| link.count)
    }

    pub(super) fn bytes(&self) -> u64 {
        self.tail.as_ref().map_or(0, |link| link.bytes)
    }

    pub(super) fn coverage_end(&self) -> u64 {
        self.ordered()
            .last()
            .and_then(|block| block.offset.checked_add(block.size))
            .unwrap_or(0)
    }

    pub(super) fn contiguous_bytes(&self) -> u64 {
        let mut end = 0;
        for block in self.ordered() {
            if block.offset != end {
                break;
            }
            let Some(next) = end.checked_add(block.size) else {
                break;
            };
            end = next;
        }
        end
    }

    pub(super) fn push(&mut self, block: Block) {
        self.tail = Some(Arc::new(Link {
            count: self.count() + 1,
            bytes: self.bytes().saturating_add(block.size),
            previous: self.tail.take(),
            block,
        }));
    }

    pub(super) fn clear(&mut self) {
        self.tail = None;
    }

    fn pop(&mut self) -> Option<Block> {
        let tail = self.tail.take()?;
        self.tail = tail.previous.clone();
        Some(tail.block.clone())
    }

    pub(super) fn truncate(&mut self, count: u64) {
        while self.count() > count {
            self.pop();
        }
    }

    pub(super) fn ordered(&self) -> Vec<Block> {
        let mut copy = self.clone();
        let mut order = Vec::new();
        while let Some(block) = copy.pop() {
            order.push(block);
        }
        order.reverse();
        order.sort_by_key(|block| block.offset);
        order
    }

    pub(super) fn retain_contiguous(&mut self, end: u64) {
        let mut kept = Vec::new();
        let mut cursor = 0;
        for block in self.ordered() {
            if block.offset != cursor || block.offset.saturating_add(block.size) > end {
                break;
            }
            cursor = cursor.saturating_add(block.size);
            kept.push(block);
        }
        *self = Self::default();
        for block in kept {
            self.push(block);
        }
    }

    pub(super) fn delta(&self, next: &Self) -> (u64, Vec<Block>) {
        let mut old = self.clone();
        let mut new = next.clone();
        let mut additions = Vec::new();
        old.truncate(new.count());
        while new.count() > old.count() {
            additions.extend(new.pop());
        }
        while let (Some(a), Some(b)) = (&old.tail, &new.tail) {
            if Arc::ptr_eq(a, b) {
                break;
            }
            old.pop();
            additions.extend(new.pop());
        }
        additions.reverse();
        (old.count(), additions)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(offset: u64, size: u64) -> Block {
        Block {
            offset,
            size,
            hash: "a".repeat(64),
        }
    }

    #[test]
    fn out_of_order_intervals_report_exact_coverage_and_serial_prefix() {
        let mut coverage = Coverage::default();
        coverage.push(block(8, 4));
        coverage.push(block(0, 4));
        assert_eq!(coverage.bytes(), 8);
        assert_eq!(coverage.contiguous_bytes(), 4);
        assert_eq!(
            coverage
                .ordered()
                .iter()
                .map(|b| b.offset)
                .collect::<Vec<_>>(),
            [0, 8]
        );
        coverage.retain_contiguous(4);
        assert_eq!(coverage.bytes(), 4);
        assert_eq!(coverage.contiguous_bytes(), 4);
    }

    #[test]
    fn a_gap_does_not_count_as_contiguous_progress() {
        let mut coverage = Coverage::default();
        coverage.push(block(0, 4));
        coverage.push(block(8, 4));
        assert_eq!(coverage.bytes(), 8);
        assert_eq!(coverage.contiguous_bytes(), 4);
        coverage.retain_contiguous(4);
        assert_eq!(coverage.bytes(), 4);
    }
}
