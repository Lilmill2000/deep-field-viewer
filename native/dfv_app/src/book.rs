//! `convert <files or folders>... --out NAME.pdf` (or `NAME.tif`): all pictures
//! become the pages of one file (PHASE6_DESIGN 6.5, item F15), in the order
//! given, each file with all of its pages.
//!
//! It is saved whole or not at all: a page that is missing from an album would go
//! unnoticed. What `--if-exists` says of the new file is what it says of one that
//! many become (`names`), and none of the pictures given is written over.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;

use dfv_engine::export::{anim, formats, pages, target, Lost, Refusal};
use dfv_engine::paths::long_path;
use dfv_engine::{plain_words, worker_count, Budget, Doing, Error};

use crate::batch::{lock, told_apart, Batch, IfExists, Line};
use crate::args::Convert;
use crate::cmd_convert::{fitted, opening, refusal_of, request, Done};
use crate::cmd_decode::{cancel_asked, name_of};
use crate::find::{find, Left, Picture};
use crate::names::{Names, Place};
use crate::trace::Trace;
use crate::{console, files, json, words, EXIT_CANCELLED, EXIT_DONE, EXIT_FAILED};

/// Whether `--out` names a file that all pictures go into.
pub fn asked(batch: &Batch, out: &Path) -> bool {
    let named = formats::format_for_path(out).is_some_and(|f| f.key == batch.each.format && pages::takes(f.key));
    named && !std::fs::metadata(long_path(out)).is_ok_and(|m| m.is_dir())
}

/// Save them all as `out`. Gives the exit code.
pub fn run(batch: &Batch, out: &Path, trace: &mut Trace) -> i32 {
    let started = Instant::now();
    let line = Mutex::new(Line::new(batch.json));
    let stop = console::cancel_flag();
    let mut found = find(&batch.inputs, batch.recurse, out, stop, &mut |n| {
        let mut line = lock(&line);
        if line.due() {
            line.show(&words::looking(n));
        }
    });
    // (What an earlier run saved in a folder given isn't a page of itself.)
    let looked = given_too(out, &mut found.pictures, &batch.inputs);
    let given = looked.as_ref().is_ok_and(|given| *given);

    let ext = out.extension().map_or_else(String::new, |e| format!(".{}", e.to_string_lossy()));
    let folder = out.parent().unwrap_or(Path::new(""));
    let book = [Picture { path: out.into(), under: PathBuf::new(), bytes: 0 }];
    let if_exists = if given && batch.if_exists == IfExists::Replace { IfExists::Rename } else { batch.if_exists };
    let names = Names::new(&book, folder, &ext, if_exists);
    // What is told of single pictures; `true`: that it is damaged (`Lost::Pages`).
    let mut warned: Vec<(PathBuf, String, bool)> = Vec::new();
    // (`Err`: the exit code, the picture that it is about, if any, and the words.)
    let done = match looked {
        Ok(_) => save(batch, &found.pictures, &found.failed, &names, &line, &mut warned),
        Err(e) => Err(couldnt(out, &e)),
    };

    lock(&line).show("");
    let seconds = started.elapsed().as_secs_f64();
    let bytes = done.as_ref().map_or(0, |d| d.as_ref().map_or(0, |(saved, _)| saved.bytes));
    trace.set("out", json::path(out));
    trace.set("fmt", json::str(batch.each.format));
    trace.set("save_s", json::float(Some(seconds)));
    trace.set("bytes", bytes.to_string());
    let exit = done.as_ref().map_or_else(|e| e.0, |_| EXIT_DONE);
    if batch.json {
        for (path, left) in &found.left_out {
            told_apart(path, left.key(), None);
        }
        if let Err((_, path, said)) = &done {
            told_apart(path.as_deref().unwrap_or(out), if exit == EXIT_CANCELLED { "cancelled" } else { "failed" }, Some(said));
        }
        let saved = done.as_ref().ok().and_then(Option::as_ref);
        let damaged = warned.iter().filter(|w| w.2).map(|(path, said, _)| format!("{}: {said}", path.to_string_lossy()));
        let lost = saved.iter().flat_map(|(s, _)| s.lost.iter().map(Lost::words)).chain(damaged);
        let mut o = json::Obj::new();
        o.put("result", json::str(match (exit, saved) {
            (EXIT_CANCELLED, _) => "cancelled",
            (_, Some(_)) => "saved",
            (EXIT_DONE, None) => "skipped",
            _ => "failed",
        }))
        .put("out", json::path(saved.map_or(out, |(_, at)| at)))
        .put("files", found.pictures.len().to_string())
        .put("pictures", saved.map_or(0, |(s, _)| s.pictures).to_string())
        .put("bytes", bytes.to_string())
        .put("lost", json::strs(lost))
        .put("left_out", found.left_out.len().to_string())
        .put("seconds", json::ms(Some(seconds)))
        .put("exit", exit.to_string());
        crate::say(&o.line());
        return exit;
    }
    for (path, warning, _) in &warned {
        crate::tell(&words::of_picture(&path.to_string_lossy(), &words::note(warning)));
    }
    for left in Left::ALL {
        let paths: Vec<_> = found.left_out.iter().filter(|(_, was)| *was == left).map(|(p, _)| p).collect();
        if !paths.is_empty() {
            crate::tell(&words::left_out(left, &paths));
        }
    }
    match done {
        Ok(Some((saved, at))) => {
            saved.lost.iter().for_each(|lost| crate::tell(&words::note(&lost.words())));
            crate::say(&words::saved_book(&at.to_string_lossy(), saved.pictures, found.pictures.len(), bytes, seconds));
        }
        Ok(None) => crate::say(&words::skipped_book(&out.to_string_lossy())),
        Err((_, Some(path), said)) => {
            crate::tell(&words::of_picture(&path.to_string_lossy(), &said));
            crate::tell(&words::no_book(&name_of(out)));
        }
        Err((_, None, said)) => crate::tell(&said),
    }
    exit
}

/// Leave `out` itself out of `pictures` where only its folder was given: whether it is still one of
/// them, and must stay. Err: there is no memory to look.
fn given_too(out: &Path, pictures: &mut Vec<Picture>, inputs: &[OsString]) -> Result<bool, Error> {
    let Some(there) = files::sure_id(out)? else {
        return Ok(false);
    };
    let mut given = false;
    for i in (0..pictures.len()).rev() {
        let path = &pictures[i].path;
        if files::sure_id(path)? == Some(there) {
            if inputs.iter().any(|given| Path::new(given) == path) {
                given = true;
            } else {
                pictures.remove(i);
            }
        }
    }
    Ok(given)
}

type Failed = (i32, Option<PathBuf>, String);

fn couldnt(to: &Path, e: &Error) -> Failed {
    (EXIT_FAILED, None, words::couldnt_save(&name_of(to), &plain_words(e, Doing::Save)))
}

/// What was saved, and where; None: a file is there, and stays.
fn save(
    batch: &Batch,
    pictures: &[Picture],
    missing: &[(PathBuf, String)],
    names: &Names,
    line: &Mutex<Line>,
    warned: &mut Vec<(PathBuf, String, bool)>,
) -> Result<Option<(dfv_engine::export::Saved, PathBuf)>, Failed> {
    let stop = console::cancel_flag();
    if cancel_asked() {
        return Err((EXIT_CANCELLED, None, words::CANCELLED_SAVE.into()));
    }
    if let Some((path, why)) = missing.first() {
        return Err((EXIT_FAILED, Some(path.clone()), why.clone()));
    }
    if pictures.is_empty() {
        return Err((EXIT_FAILED, None, words::saved_many(0, 0, 0, "", 0, 0.0)));
    }
    let to = match names.ready(0) {
        Ok(Place::Save(to)) => to,
        Ok(Place::Taken(_)) => return Ok(None),
        Err(e) => return Err(couldnt(names.place(0).path(), &e)),
    };
    if let Some(folder) = to.parent().filter(|f| !f.as_os_str().is_empty()) {
        let made = target::make_folder(folder);
        made.map_err(|why| (EXIT_FAILED, None, words::no_folder(&folder.to_string_lossy(), &why)))?;
    }
    let c = &batch.each;
    let fmt = formats::save(c.format).expect("`refused` looked it up");
    let cores = c.testing.workers.unwrap_or_else(worker_count);
    let budget = Budget { workers: cores.max(2), ..Budget::now() };
    let budget = Budget { ram: c.testing.ram.unwrap_or(budget.ram), ..budget };
    let part = target::part_path(&to);
    let req = dfv_engine::export::Request { part: Some(part.clone()), ..request(c, fmt, cores, None) };
    // (Each page is made smaller from its own size.)
    let of_each = |h: &dfv_engine::Header| {
        let mut req = req.clone();
        fitted(c, h, &mut req);
        Ok(req)
    };
    // (Of a RAW how it is opened differs.)
    let how = |p: &Picture| opening(&Convert { input: p.path.clone().into(), ..c.clone() });
    let files: Vec<_> = pictures.iter().map(|p| pages::Pages { path: p.path.clone(), how: how(p), one: c.page.is_some() }).collect();
    let (at, warnings) = (Mutex::new((0, false)), Mutex::new(Vec::new()));
    let refused = |i, opened| *lock(&at) = (i, opened);
    let written = |i: usize, store: &dfv_engine::Store, broken: Option<Lost>| {
        let said = store.status().warning().or_else(|| store.header().moves.then(|| words::one_of_film(store.header()).into()));
        let said = said.map(|w| (w, false)).into_iter().chain(broken.map(|lost| (lost.words(), true)));
        lock(&warnings).extend(said.map(|(w, broken)| (pictures[i].path.clone(), w, broken)));
        let mut line = lock(line);
        if line.due() {
            line.show(&words::so_far(i, pictures.len(), 0));
        }
    };
    let list = pages::List { files: &files, budget, written: &written, refused: &refused };
    let mut saved = anim::export_many(anim::Source::Pages(list), &of_each, &to, stop).map_err(|refusal| {
        let (at, opened) = *lock(&at);
        let path = &pictures[at].path;
        let done = match refusal {
            Refusal::Load(e) if !opened => Done::error(&e, Doing::Open, &name_of(path)),
            refusal => refusal_of(refusal, &name_of(path), &to),
        };
        (done.exit, (done.exit != EXIT_CANCELLED).then(|| path.clone()), done.said)
    })?;
    // (That is told with the name of the file.)
    saved.lost.retain(|lost| !matches!(lost, Lost::Pages(_)));
    *warned = warnings.into_inner().unwrap_or_else(|p| p.into_inner());
    match names.put(0, None, &part) {
        Ok(Place::Save(at)) => Ok(Some((saved, at))),
        Ok(Place::Taken(_)) => Ok(None),
        Err(e) => Err(couldnt(&to, &e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page that is the new file itself stays if it was given by name, and isn't one if only its
    /// folder was; without the memory to look it is neither.
    #[test]
    fn the_new_file_among_the_pictures() {
        let dir = std::env::temp_dir().join(format!("dfv-app-book-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["a.tif", "b.tif"] {
            std::fs::write(dir.join(f), f).unwrap();
        }
        let all = || ["a.tif", "b.tif"].map(|f| Picture { path: dir.join(f), under: PathBuf::new(), bytes: 1 }).to_vec();
        let (out, by_name, folder) = (dir.join("b.tif"), [dir.join("a.tif").into(), dir.join("b.tif").into()], [dir.clone().into()]);
        let asked = |out: &Path, inputs: &[OsString]| {
            let mut pictures = all();
            given_too(out, &mut pictures, inputs).map(|given| (given, pictures.len()))
        };
        assert_eq!(asked(&out, &by_name).unwrap(), (true, 2));
        assert_eq!(asked(&out, &folder).unwrap(), (false, 1));
        assert_eq!(asked(&dir.join("new.tif"), &folder).unwrap(), (false, 2));
        for look in 1..=3 {
            files::tests::no_memory_at(look);
            assert!(asked(&out, &by_name).is_err(), "look {look}");
            assert!(files::tests::was_refused());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
