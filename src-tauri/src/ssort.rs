// 並べ替えを 1 つにまとめる（exe を小さくするため・2026-12-13）。
// 標準の sort_by は呼ぶ場所の型・比べ方ごとに約 3KB の本体ができる（30 か所あまりで 100KB）。
// ここでは「番号の並べ替え」1 つを全部で使い回し、各場所には比べ方の小さな関数だけが残る。
// 標準と同じく安定（同じ値どうしは元の順のまま）。比べる回数は n log n。
use std::cmp::Ordering;

/// 0..n の番号を、le(a, b)（a を b より前に置いてよい）で安定に並べた順を返す（下から上への併合）。
#[inline(never)]
fn sorted_index(n: usize, le: &mut dyn FnMut(usize, usize) -> bool) -> Vec<usize> {
    let mut a: Vec<usize> = (0..n).collect();
    let mut b: Vec<usize> = vec![0; n];
    let mut w = 1;
    while w < n {
        let mut s = 0;
        while s < n {
            let m = (s + w).min(n);
            let e = (s + 2 * w).min(n);
            let (mut i, mut j, mut k) = (s, m, s);
            while i < m && j < e {
                if le(a[i], a[j]) {
                    b[k] = a[i];
                    i += 1;
                } else {
                    b[k] = a[j];
                    j += 1;
                }
                k += 1;
            }
            b[k..k + (m - i)].copy_from_slice(&a[i..m]);
            k += m - i;
            b[k..k + (e - j)].copy_from_slice(&a[j..e]);
            s = e;
        }
        std::mem::swap(&mut a, &mut b);
        w *= 2;
    }
    a
}

/// 新しい位置 j に元の idx[j] 番目が来るように入れ替える（入れ替えだけで行う）
fn apply<T>(v: &mut [T], idx: &[usize]) {
    let mut done = vec![false; v.len()];
    for i in 0..v.len() {
        if done[i] {
            continue;
        }
        let mut j = i;
        loop {
            done[j] = true;
            let k = idx[j];
            if k == i {
                break;
            }
            v.swap(j, k);
            j = k;
        }
    }
}

pub trait SSort<T> {
    fn ssort_by<F: FnMut(&T, &T) -> Ordering>(&mut self, f: F);
    fn ssort(&mut self)
    where
        T: Ord,
    {
        self.ssort_by(|a, b| a.cmp(b))
    }
    fn ssort_by_key<K: Ord, F: FnMut(&T) -> K>(&mut self, mut f: F) {
        self.ssort_by(|a, b| f(a).cmp(&f(b)))
    }
}

impl<T> SSort<T> for [T] {
    fn ssort_by<F: FnMut(&T, &T) -> Ordering>(&mut self, mut f: F) {
        let n = self.len();
        if n < 2 {
            return;
        }
        let idx = {
            let s: &[T] = self;
            sorted_index(n, &mut |a, b| f(&s[a], &s[b]) != Ordering::Greater)
        };
        apply(self, &idx);
    }
}

#[cfg(test)]
mod tests {
    use super::SSort;

    #[test]
    fn same_as_std_stable_sort() {
        let mut seed = 12345u64;
        for n in [0usize, 1, 2, 3, 7, 16, 33, 100, 1000] {
            let v: Vec<(u8, usize)> = (0..n)
                .map(|i| {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    ((seed >> 59) as u8, i)
                })
                .collect();
            let mut a = v.clone();
            let mut b = v.clone();
            a.sort_by_key(|x| x.0);
            b.ssort_by_key(|x| x.0);
            assert_eq!(a, b, "n={n}");
            let mut c = v.clone();
            let mut d = v;
            c.sort();
            d.ssort();
            assert_eq!(c, d);
        }
    }
}
