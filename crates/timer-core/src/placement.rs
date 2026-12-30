//! 一覧を開閉したときの、ウィンドウの上端の位置（物理ピクセル）。時計を画面の同じ場所に残す。

/// 開いたときの上端。`closed` は閉じているときの上端、`list` は一覧の高さ、`closed_height` は閉じているときの高さ
pub fn open_top(
    closed: i32,
    timer_at_bottom: bool,
    closed_height: i32,
    list: i32,
    area: std::ops::Range<i32>,
) -> i32 {
    let top = if timer_at_bottom {
        closed - list
    } else {
        // 下にはみ出す分だけ、上にずらす
        closed.min(area.end - closed_height - list)
    };
    // 上にはみ出すとタイトルバーがつかめなくなる。もともと上にはみ出していたら、それより下げない
    top.max(area.start.min(closed))
}

/// 開いているときの上端から求めた、閉じたときの上端
pub fn closed_top(open: i32, timer_at_bottom: bool, list: i32) -> i32 {
    if timer_at_bottom {
        open + list
    } else {
        open
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_upward_and_comes_back() {
        let top = open_top(850, true, 190, 400, 0..1040);
        assert_eq!(top, 450);
        assert_eq!(closed_top(top, true, 400), 850);
    }

    #[test]
    fn opens_downward() {
        assert_eq!(open_top(100, false, 190, 400, 0..1040), 100);
        assert_eq!(closed_top(100, false, 400), 100);
    }

    #[test]
    fn stays_on_screen() {
        assert_eq!(open_top(850, false, 190, 400, 0..1040), 450);
        assert_eq!(open_top(100, true, 190, 400, 0..1040), 0);
        // 上にあるディスプレイ
        assert_eq!(open_top(-300, true, 190, 400, -1080..0), -700);
        // 画面が低くて入りきらないときは、上端を優先する
        assert_eq!(open_top(100, false, 190, 400, 0..500), 0);
    }
}
