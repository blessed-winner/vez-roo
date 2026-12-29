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

    pub(super) fn push(&mut self, block: Block) {
        self.tail = Some(Arc::new(Link {
            count: self.count() + 1,
            bytes: self.bytes() + block.size,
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
        order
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
