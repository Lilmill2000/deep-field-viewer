# SPDX-FileCopyrightText: 2027 Lilmill2000
# SPDX-License-Identifier: AGPL-3.0-or-later
"""The part of run.py that needs a browser. Runs in Playwright's container, started by run.py
with what it has to know in GIVEN. Each check is one line of JSON."""
import json
import os
import re

from playwright.sync_api import sync_playwright

GIVEN = json.loads(os.environ["GIVEN"])
URL = GIVEN["url"]
OPEN = ["camera.cr3", "camera.nef", "camera.dng", "made.psd", "made.exr", "made.fits", "made.jxl", "made.avif", "made.jp2", "made.hdr", "made.tga", "made.qoi",
        "made.dds", "made.sgi", "made.jxr", "scan.dcm", "turned.jpg", "made.png"]
SHOWN = """() => { const i = document.querySelector('.viewer__file--active img'); return i && i.complete ? [i.naturalWidth, i.naturalHeight, i.currentSrc] : null }"""


def check(good, what, more=""):
    print(json.dumps({"good": bool(good), "what": what, "more": str(more)[:500]}), flush=True)


def shown(page):
    """The size and address of the picture in the Viewer, when it is there."""
    for _ in range(60):
        got = page.evaluate(SHOWN)
        if got and got[0]:
            return got
        page.wait_for_timeout(250)
    return None


def close_welcome(page):
    page.wait_for_timeout(1500)
    for button in ("#firstrunwizard button[aria-label='Close']", "[role=dialog] button[aria-label='Close']"):
        if page.locator(button).count():
            page.locator(button).first.click()
            page.wait_for_timeout(700)


def files(page):
    page.goto(URL + "/index.php/apps/files/files")
    page.wait_for_selector("[data-cy-files-list-row-name]", timeout=60000)
    close_welcome(page)
    names = OPEN + ["more.heic"] * GIVEN["heic"]
    for name in names:
        page.evaluate("name => OCA.Viewer.open({ path: '/' + name })", name)
        got = shown(page)
        check(got and "preview" in got[2], f"the Viewer opens {name}" + (f": {got[0]} x {got[1]}" if got else ""), got)
        if name in ("camera.cr3", "made.exr"):
            page.screenshot(path=f"/out/{name}.png")
        page.evaluate("OCA.Viewer.close()")
        page.wait_for_timeout(300)
    page.goto(URL + "/index.php/apps/files/files?dir=/shared")
    page.locator("[data-cy-files-list-row-name='made.exr'] [data-cy-files-list-row-name-link]").click()
    got = shown(page)
    check(got and "preview" in got[2], "a click on a file opens it there", got)
    first = got and got[2]
    page.keyboard.press("ArrowRight")
    page.wait_for_timeout(1500)
    got = shown(page)
    check(got and got[2] != first, "the arrow key goes to the next", got)
    page.keyboard.press("Escape")
    row = page.locator("[data-cy-files-list-row-name='made.exr']")
    row.locator("[data-cy-files-list-row-actions] button").last.click()
    page.get_by_role("menuitem", name="Save as").first.click()
    page.wait_for_timeout(700)
    menu = " ".join(page.locator("[role=menuitem]").all_inner_texts())
    check(all(word in menu for word in ("JPEG", "PNG", "WebP", "AVIF", "TIFF")), "the menu \"Save as\" has the five formats", menu)
    page.screenshot(path="/out/menu.png")
    page.keyboard.press("Escape")


def settings(page):
    here = URL + "/index.php/settings/admin/dfv_previews"
    page.goto(here)
    address = page.get_by_label("Address", exact=True)
    address.wait_for()
    check(address.input_value() == GIVEN["server"] and "It opens: JPEG" in page.locator("main, #app-content").first.inner_text(), "the settings page shows the address and what the server opens", address.input_value())
    page.screenshot(path="/out/settings.png")
    with page.expect_response(lambda r: "declarative/value" in r.url and r.status == 200):
        address.fill(GIVEN["server"] + "/")
    with page.expect_response(lambda r: "declarative/value" in r.url and r.status == 200):
        page.get_by_text("Also JPEG, PNG").first.click()
    if GIVEN["token"]:
        secret = page.get_by_label("Token", exact=True)
        check(secret.input_value() == "dummySecret", "the token isn't in the page")
        secret.fill(GIVEN["token"])
        dialog = page.get_by_role("dialog").locator("input[type=password]")
        page.wait_for_timeout(2500)
        if dialog.count():
            dialog.fill(GIVEN["password"])
            with page.expect_response(lambda r: "declarative/value-sensitive" in r.url and r.status == 200):
                page.keyboard.press("Enter")
        page.wait_for_timeout(1000)
    page.wait_for_timeout(3500)  # so long Nextcloud keeps settings in memory
    page.goto(here)
    address.wait_for()
    check(address.input_value() == GIVEN["server"] + "/" and page.get_by_role("switch").or_(page.get_by_role("checkbox")).first.is_checked(), "address and switch are saved", address.input_value())
    with page.expect_response(lambda r: "declarative/value" in r.url and r.status == 200):
        page.get_by_text("Also JPEG, PNG").first.click()
    page.goto(URL + "/index.php/settings/admin/overview")
    page.get_by_text("Checking your server").wait_for()
    page.get_by_text("Checking your server").wait_for(state="hidden", timeout=180000)
    page.screenshot(path="/out/overview.png", full_page=True)
    check("dfv-server" not in page.locator("#security-warning, main").first.inner_text(), "the overview has no complaint")
    page.wait_for_timeout(4000)
    page.goto(here)
    address.wait_for()
    check("It opens: JPEG" in page.locator("main, #app-content").first.inner_text(), "and it has asked the server: what was typed in works")


def share(browser):
    page = browser.new_page()
    page.goto(URL + GIVEN["share"])
    page.locator("[data-cy-files-list-row-name='made.jxl'] [data-cy-files-list-row-name-link]").click(timeout=60000)
    got = shown(page)
    check(got and got[0] and "preview" in got[2], "a shared folder opened by a stranger shows them too", got)
    page.screenshot(path="/out/share.png")


with sync_playwright() as p:
    browser = p.chromium.launch()
    page = browser.new_context(viewport={"width": 1500, "height": 900}).new_page()
    page.set_default_timeout(30000)
    errors = []
    page.on("console", lambda m: errors.append(m.text[:300]) if m.type == "error" else None)
    page.on("pageerror", lambda e: errors.append("thrown: " + str(e)[:300]))
    page.goto(URL + "/index.php/login")
    page.fill("#user", "admin")
    page.fill("#password", GIVEN["password"])
    page.keyboard.press("Enter")
    page.wait_for_url(re.compile("/apps/"), timeout=60000)
    for part in (files, settings):
        try:
            part(page)
        except Exception as e:
            page.screenshot(path=f"/out/failed-{part.__name__}.png")
            check(False, f"{part.__name__} came to its end", e)
    try:
        share(browser)
    except Exception as e:
        check(False, "share came to its end", e)
    # (AbortError: it was closed here before it had listed the folder.)
    ours = [e for e in errors if ("dfv_previews" in e or "apps/viewer" in e) and "AbortError" not in e]
    check(not ours, "the browser's console has no errors of the app or the Viewer", ours[:4])
    check(True, "done")
