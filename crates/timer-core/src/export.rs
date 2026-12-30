//! CSV。記録は 1 つの区間を 1 行に、集計は 1 つの工程を 1 行にする。

use crate::tracker::review::{Review, StepReview};
use crate::tracker::Record;

/// 見出しや値の、言語によって変わる文字
pub struct Labels {
    /// 日付、開始、終了、時間（分）、種類、タスク、工程、ページ、終わり方
    pub header: [&'static str; 9],
    pub work: &'static str,
    pub rest: &'static str,
    /// 終わった理由（[`crate::tracker::EndedBy`] の文字）を、読める言葉にする
    pub ended_by: fn(&str) -> &str,
}

/// Excel がそのまま開けるように、BOM を付けて、改行は CRLF にする
pub fn csv(records: &[Record], labels: &Labels) -> String {
    let mut out = String::from('\u{feff}');
    push_row(&mut out, &labels.header);
    for record in records {
        let kind = if record.rest {
            labels.rest
        } else {
            labels.work
        };
        push_row(
            &mut out,
            &[
                &record.date,
                &record.started,
                &record.ended,
                &format!("{:.2}", record.millis as f64 / 60_000.0),
                kind,
                record.task.as_deref().unwrap_or_default(),
                record.step.as_deref().unwrap_or_default(),
                &record.page.map(|p| p.to_string()).unwrap_or_default(),
                record.ended_by.as_deref().map_or("", labels.ended_by),
            ],
        );
    }
    out
}

/// 工程ごとの集計。`header` は、タスク、工程、時間（分）、完了した数、全部の数、
/// 1 つあたりの平均、最短、最長（分）、残りの見込みの下と上（分）、最初の日、最後の日
pub fn summary_csv(reviews: &[Review], header: &[&str; 12]) -> String {
    let mut out = String::from('\u{feff}');
    push_row(&mut out, header);
    for review in reviews {
        for step in &review.steps {
            push_step(&mut out, &review.title, step);
        }
        // 工程を決めずに作業した時間。工程のない TODO は、ここに全部入る
        if review.other > 0 {
            let days = &review.days;
            let (first, last) = match review.steps.is_empty() {
                true => (days.first(), days.last()),
                false => (None, None),
            };
            push_row(
                &mut out,
                &[
                    &review.title,
                    "",
                    &minutes(Some(review.other)),
                    "",
                    "",
                    "",
                    "",
                    "",
                    "",
                    "",
                    first.map_or("", String::as_str),
                    last.map_or("", String::as_str),
                ],
            );
        }
    }
    out
}

fn push_step(out: &mut String, task: &str, step: &StepReview) {
    push_row(
        out,
        &[
            task,
            &step.title,
            &minutes(Some(step.seconds)),
            &step.done.to_string(),
            &step.total.to_string(),
            &minutes(step.average),
            &minutes(step.shortest),
            &minutes(step.longest),
            &minutes(step.remaining.map(|r| r.low)),
            &minutes(step.remaining.map(|r| r.high)),
            step.first.as_deref().unwrap_or_default(),
            step.last.as_deref().unwrap_or_default(),
        ],
    );
}

fn minutes(seconds: Option<i64>) -> String {
    seconds.map_or(String::new(), |s| format!("{:.2}", s as f64 / 60.0))
}

fn push_row(out: &mut String, fields: &[&str]) {
    for (i, field) in fields.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        if field.contains(['"', ',', '\r', '\n']) {
            out.push('"');
            out.push_str(&field.replace('"', "\"\""));
            out.push('"');
        } else {
            out.push_str(field);
        }
    }
    out.push_str("\r\n");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tracker::review::Range;

    const LABELS: Labels = Labels {
        header: ["d", "s", "e", "min", "kind", "task", "step", "page", "end"],
        work: "work",
        rest: "rest",
        ended_by: |reason| match reason {
            "paused" => "Paused",
            other => other,
        },
    };

    fn record() -> Record {
        Record {
            date: "2026-12-30".into(),
            started: "2026-12-30 23:59:00".into(),
            ended: "2026-12-31 00:00:30".into(),
            millis: 90_000,
            rest: false,
            task: Some("a".into()),
            step: Some("x".into()),
            page: Some(3),
            ended_by: Some("paused".into()),
        }
    }

    #[test]
    fn writes_a_row_per_record() {
        let rest = Record {
            rest: true,
            task: None,
            step: None,
            page: None,
            ended_by: None,
            ..record()
        };
        assert_eq!(
            csv(&[record(), rest], &LABELS),
            "\u{feff}d,s,e,min,kind,task,step,page,end\r\n\
             2026-12-30,2026-12-30 23:59:00,2026-12-31 00:00:30,1.50,work,a,x,3,Paused\r\n\
             2026-12-30,2026-12-30 23:59:00,2026-12-31 00:00:30,1.50,rest,,,,\r\n"
        );
    }

    #[test]
    fn writes_a_row_per_step() {
        let step = StepReview {
            id: 1,
            title: "x".into(),
            seconds: 5400,
            per_page: true,
            done: 1,
            total: 3,
            average: Some(3600),
            shortest: Some(3600),
            longest: Some(3600),
            remaining: Some(Range {
                low: 5400,
                mean: 7200,
                high: 9000,
            }),
            first: Some("2026-12-01".into()),
            last: Some("2026-12-02".into()),
        };
        let review = Review {
            title: "a".into(),
            seconds: 5490,
            other: 90,
            days: vec!["2026-12-01".into()],
            steps: vec![step],
            remaining: None,
            unknown: Vec::new(),
            usual: None,
            today: String::new(),
            due: None,
            days_left: None,
            pace: None,
            available: None,
            rushed_from: None,
        };
        let text = summary_csv(&[review], &["h"; 12]);
        let rows: Vec<_> = text.split("\r\n").skip(1).collect();
        assert_eq!(
            rows,
            [
                "a,x,90.00,1,3,60.00,60.00,60.00,90.00,150.00,2026-12-01,2026-12-02",
                "a,,1.50,,,,,,,,,",
                ""
            ]
        );
    }

    #[test]
    fn quotes_only_when_needed() {
        let task = Record {
            task: Some("a, \"b\"".into()),
            step: Some("1\n2".into()),
            ..record()
        };
        let text = csv(&[task], &LABELS);
        assert!(
            text.contains(",work,\"a, \"\"b\"\"\",\"1\n2\",3,"),
            "{text}"
        );
    }
}
