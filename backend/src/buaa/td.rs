//! BUAA health cloud (TD) fitness counts for the current semester.

use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use super::webvpn::route_url;
use super::{BuaaError, Http, Net, Result, err, http, is_auth_wall, sso};
use crate::App;

const ENTRY_URL: &str = "http://10.212.28.38/index.php";
const OVERVIEW_URL: &str = "http://10.212.28.38/main.php?module=stu&title=stu_sun_score";
const CODES: [&str; 4] = ["888", "802", "803", "804"];

static YEAR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"\bvar\s+xn\s*=\s*['"](\d{4}-\d{4})['"]"#).expect("static year regex"));
static TERM_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"\bvar\s+xq\s*=\s*['"]([12])['"]"#).expect("static term regex"));

#[derive(Serialize, Deserialize)]
pub struct Overview {
    pub academic_year: String,
    pub semester: i64,
    pub term_name: String,
    pub term_count: Option<f64>,
    pub attendance_count: Option<f64>,
    pub activity_count: Option<f64>,
    pub running_count: Option<f64>,
}

fn count(cell: &str) -> Result<f64> {
    let value = cell.split(['（', '(']).next().unwrap_or_default().trim();
    if value.is_empty() {
        return Ok(0.0);
    }
    let n: f64 = value.parse().map_err(|_| BuaaError::Other("体能锻炼记录格式无效".into()))?;
    if !n.is_finite() || !(0.0..=1_000_000.0).contains(&n) {
        return err("体能锻炼记录超出有效范围");
    }
    Ok(n)
}

fn tables(html: &str) -> Vec<Vec<Vec<String>>> {
    let doc = scraper::Html::parse_document(html);
    let sel = |s| scraper::Selector::parse(s).expect("static html selector");
    let (table, tr, cell) = (sel("table"), sel("tr"), sel("td, th"));
    doc.select(&table)
        .map(|t| {
            t.select(&tr)
                .map(|row| row.select(&cell).map(|c| c.text().collect::<String>().trim().to_owned()).collect())
                .collect()
        })
        .collect()
}

fn parse_overview(html: &str) -> Result<Overview> {
    let (Some(year), Some(term)) = (YEAR_RE.captures(html), TERM_RE.captures(html)) else {
        return err("健康云页面缺少当前学年学期");
    };
    let (year, term) = (year[1].to_owned(), term[1].to_owned());
    for table in tables(html) {
        let Some(headers) = table.first().filter(|h| h.len() >= 2 && h[0] == "学年" && h[1] == "学期") else {
            continue;
        };
        let columns: Vec<Option<usize>> = CODES
            .iter()
            .map(|code| {
                let tags = [format!("({code})"), format!("（{code}）"), format!("({code}）"), format!("（{code})")];
                headers.iter().position(|h| tags.iter().any(|t| h.contains(t.as_str())))
            })
            .collect();
        if columns[0].is_none() {
            continue;
        }
        let row = table[1..].iter().find(|r| r.len() >= 2 && r[0] == year && r[1] == term);
        let mut counts = [None; 4];
        for (slot, column) in counts.iter_mut().zip(&columns) {
            if let (Some(row), Some(col)) = (row, column) {
                let cell = row.get(*col).ok_or_else(|| BuaaError::Other("健康云记录表格结构无效".into()))?;
                *slot = Some(count(cell)?);
            }
        }
        let [term_count, attendance_count, activity_count, running_count] = counts;
        return Ok(Overview {
            term_name: format!("{year} 学年第 {term} 学期"),
            academic_year: year,
            semester: term.parse().unwrap_or(1),
            term_count,
            attendance_count,
            activity_count,
            running_count,
        });
    }
    err("健康云页面缺少体能锻炼表格")
}

async fn get(http: &Http, url: &str, net: Net) -> Result<String> {
    let resp = http.get(&route_url(url, net)).await?;
    if is_auth_wall(&resp) {
        return Err(BuaaError::SessionExpired("健康云统一认证会话已过期".into()));
    }
    if resp.status != 200 {
        return err(format!("健康云请求失败 (状态 {})", resp.status));
    }
    Ok(resp.text())
}

pub async fn overview(app: &App, net: Net) -> Result<Overview> {
    for attempt in 0..2 {
        let http = http(app, net, true);
        let result = async {
            get(&http, ENTRY_URL, net).await?;
            parse_overview(&get(&http, OVERVIEW_URL, net).await?)
        }
        .await;
        match result {
            Err(BuaaError::SessionExpired(_)) if attempt == 0 => {
                sso::login(app, net, None).await?;
            }
            Err(BuaaError::Timeout(_)) => return err("健康云网络请求失败"),
            other => return other,
        }
    }
    Err(BuaaError::SessionExpired("健康云会话刷新失败".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_current_term_counts() {
        let html = r#"<script>var xn = "2026-2027"; var xq = '1';</script>
            <table><tr><th>学年</th><th>学期</th><th>合计(888)</th><th>考勤机（802）</th><th>奔跑(804)</th></tr>
            <tr><td>2025-2026</td><td>2</td><td>30</td><td>30</td><td>0</td></tr>
            <tr><td>2026-2027</td><td>1</td><td>12.5（含补录）</td><td>10</td><td></td></tr></table>"#;
        let o = parse_overview(html).unwrap();
        assert_eq!(o.term_name, "2026-2027 学年第 1 学期");
        assert_eq!(
            (o.term_count, o.attendance_count, o.activity_count, o.running_count),
            (Some(12.5), Some(10.0), None, Some(0.0))
        );
    }
}
