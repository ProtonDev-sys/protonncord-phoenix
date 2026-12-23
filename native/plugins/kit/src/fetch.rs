//! Downloading many small files, a few side by side, so a server's emojis
//! take seconds and not a minute.

/// How many are got at once.
pub const AT_ONCE: usize = 4;

/// What `get` gives for each of `items`, [`AT_ONCE`] at a time, each on a
/// thread of its own. `take` is given them in their order, by their place,
/// and says whether to go on. `None` is for a `get` that panicked. No more
/// than [`AT_ONCE`] answers are held at a time.
pub fn in_order<Item: Sync, Got: Send>(
    items: &[Item],
    get: impl Fn(&Item) -> Got + Sync,
    mut take: impl FnMut(usize, Option<Got>) -> bool,
) {
    let get = &get;
    let mut at = 0;
    for few in items.chunks(AT_ONCE) {
        let got: Vec<Option<Got>> = std::thread::scope(|scope| {
            let running: Vec<_> = few.iter().map(|item| scope.spawn(move || get(item))).collect();
            running.into_iter().map(|thread| thread.join().ok()).collect()
        });
        for got in got {
            if !take(at, got) {
                return;
            }
            at += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn answers_come_in_order_until_told_to_stop() {
        let items: Vec<usize> = (0..10).collect();
        let asked = AtomicUsize::new(0);
        let get = |item: &usize| {
            asked.fetch_add(1, Ordering::Relaxed);
            // The later of a few are the sooner done.
            std::thread::sleep(std::time::Duration::from_millis(4 - *item as u64 % 4));
            item * 2
        };
        let mut taken = Vec::new();
        in_order(&items, get, |at, got| {
            taken.push((at, got));
            true
        });
        assert_eq!(taken, (0..10).map(|at| (at, Some(at * 2))).collect::<Vec<_>>());
        asked.store(0, Ordering::Relaxed);
        in_order(&items, get, |at, _| at < 1);
        assert_eq!(asked.load(Ordering::Relaxed), AT_ONCE);
    }
}
