use super::*;
use std::{
    collections::{BTreeSet, HashMap},
    sync::{Arc, Mutex},
    thread::JoinHandle,
};
use tokio::sync::oneshot;

#[derive(Default)]
pub(super) struct Job {
    cancel: Option<oneshot::Sender<()>>,
    worker: Option<JoinHandle<()>>,
}

impl Job {
    fn cancel(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            let _ = cancel.send(());
        }
    }
    pub(super) fn finish(&mut self) {
        self.cancel();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[derive(Default)]
struct State {
    report: analysis::Report,
    picked: BTreeSet<String>,
}

impl State {
    fn display(&mut self, w: &Monitor) {
        let rules = w
            .get_keyword_rules()
            .iter()
            .map(|r| (r.original.to_lowercase(), r))
            .collect::<HashMap<_, _>>();
        self.picked
            .retain(|s| !rules.contains_key(&s.to_lowercase()));
        w.set_picked_count(self.picked.len() as i32);
        let r = &self.report;
        w.set_domain_count(r.pages.len() as i32);
        w.set_term_count(r.terms.len() as i32);
        let query = w.get_analysis_search().trim().to_lowercase();
        let mut rows = Vec::new();
        if w.get_show_domains() {
            for (host, count) in &r.pages {
                if !host.contains(&query) {
                    continue;
                }
                let kind = if host == &r.host {
                    "当前页面"
                } else if analysis::base(host) == analysis::base(&r.host) {
                    "同站内嵌页"
                } else {
                    "第三方内嵌页"
                };
                rows.push(AnalysisRow {
                    term: host.as_str().into(),
                    count: *count,
                    detail: analysis::base(host).into(),
                    category: kind.into(),
                    ..Default::default()
                });
            }
        } else {
            for (term, count, brand) in &r.terms {
                let rule = rules.get(&term.to_lowercase());
                if (w.get_hide_configured() && rule.is_some())
                    || !term.to_lowercase().contains(&query)
                {
                    continue;
                }
                let kind = match rule {
                    Some(r) if r.active => "已配置",
                    Some(_) => "已停用",
                    None if *brand => "品牌相关",
                    None if term.contains(' ') => "短语",
                    None => "单词",
                };
                rows.push(AnalysisRow {
                    term: rule
                        .map(|r| r.original.clone())
                        .unwrap_or_else(|| term.as_str().into()),
                    count: *count,
                    category: kind.into(),
                    rule_id: rule.map_or(0, |r| r.id),
                    detail: rule.map(|r| r.replacement.clone()).unwrap_or_default(),
                    picked: self.picked.contains(term),
                });
            }
        }
        if w.get_analysis_sort() == 2 {
            rows.sort_by(|a, b| a.term.as_str().cmp(b.term.as_str()));
        } else if w.get_analysis_sort() == 1 || w.get_show_domains() {
            rows.sort_by(|a, b| {
                b.count
                    .cmp(&a.count)
                    .then(a.term.as_str().cmp(b.term.as_str()))
            });
        }
        w.set_analysis_rows(model(rows));
    }
}

pub(super) fn install(ui: &Monitor) -> Rc<RefCell<Job>> {
    let job = Rc::new(RefCell::new(Job::default()));
    let state = Arc::new(Mutex::new(State::default()));
    let view = state.clone();
    let weak = ui.as_weak();
    ui.on_filter_report(move || view.lock().unwrap().display(&weak.unwrap()));
    let view = state.clone();
    let weak = ui.as_weak();
    ui.on_pick_term(move |term, on| {
        let w = weak.unwrap();
        let mut view = view.lock().unwrap();
        if on {
            view.picked.insert(term.to_string());
        } else {
            view.picked.remove(term.as_str());
        }
        w.set_picked_count(view.picked.len() as i32);
        let rows = w.get_analysis_rows();
        if let Some((i, mut row)) = rows.iter().enumerate().find(|(_, row)| row.term == term) {
            row.picked = on;
            rows.set_row_data(i, row);
        }
    });
    let view = state.clone();
    let weak = ui.as_weak();
    ui.on_open_batch(move || {
        let w = weak.unwrap();
        let view = view.lock().unwrap();
        let terms = view
            .picked
            .iter()
            .map(|s| KeywordRow {
                original: s.as_str().into(),
                ..Default::default()
            })
            .collect();
        w.set_batch_terms(model(terms));
        w.set_notice("".into());
        w.set_dialog(9);
    });
    let weak = ui.as_weak();
    ui.on_save_batch(move || {
        let w = weak.unwrap();
        let terms: Vec<_> = w.get_batch_terms().iter().collect();
        let rows: Vec<_> = terms
            .iter()
            .map(|r| (0, r.original.as_str(), r.replacement.as_str()))
            .collect();
        change_keywords(&w, |c| keywords::save_all(c, &rows));
    });
    let view = state.clone();
    let weak = ui.as_weak();
    ui.on_clear_analysis(move || {
        let w = weak.unwrap();
        *view.lock().unwrap() = State::default();
        w.set_analysis_url("".into());
        w.set_analysis_search("".into());
        w.set_batch_terms(Default::default());
        w.set_word_source("".into());
        w.set_word_alias("".into());
        w.set_analysis_note("已清空本次分析结果，已保存的规则不受影响。".into());
        w.set_analysis_error(false);
        w.set_analysis_progress(0);
        w.invoke_filter_report();
    });
    let active = job.clone();
    ui.on_cancel_analysis(move || active.borrow_mut().cancel());
    let active = job.clone();
    let weak = ui.as_weak();
    ui.on_analyze(move || {
        let w = weak.unwrap();
        if w.get_analyzing() {
            return;
        }
        let mut job = active.borrow_mut();
        job.finish();
        *state.lock().unwrap() = State::default();
        w.set_analysis_search("".into());
        w.set_show_domains(false);
        w.set_hide_configured(false);
        w.set_analysis_sort(0);
        w.set_batch_terms(Default::default());
        w.invoke_filter_report();
        w.set_analyzing(true);
        w.set_analysis_error(false);
        w.set_analysis_progress(5);
        w.set_analysis_note("正在启动独立的临时浏览器".into());
        let input = w.get_analysis_url().to_string();
        let (tx, rx) = oneshot::channel();
        job.cancel = Some(tx);
        let weak = w.as_weak();
        let state = state.clone();
        job.worker = Some(std::thread::spawn(move || {
            let outcome = analysis::run(&input, rx, |percent, note| {
                let _ = weak.upgrade_in_event_loop(move |w| {
                    w.set_analysis_progress(percent);
                    w.set_analysis_note(note.into());
                });
            })
            .map_err(|e| e.to_string());
            let _ = weak.upgrade_in_event_loop(move |w| {
                w.set_analyzing(false);
                match outcome {
                    Ok(report) => {
                        let note = if report.limited {
                            "部分页面或词条未纳入统计"
                        } else {
                            "分析完成，临时环境已销毁"
                        };
                        w.set_analysis_note(
                            format!(
                                "{}  ·  {} 个页面，{} 个候选词  ·  {note}",
                                report.host,
                                report.pages.values().sum::<i32>(),
                                report.terms.len()
                            )
                            .into(),
                        );
                        w.set_analysis_progress(100);
                        state.lock().unwrap().report = report;
                        w.invoke_filter_report();
                    }
                    Err(e) => {
                        w.set_analysis_error(e != "分析已取消");
                        w.set_analysis_progress(0);
                        w.set_analysis_note(e.into());
                    }
                }
            });
        }));
    });
    job
}
