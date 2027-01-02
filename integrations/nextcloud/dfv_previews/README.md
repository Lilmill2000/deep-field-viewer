# Deep Field Previews

A Nextcloud app (34 and 35) that lets your own **dfv-server** make the previews of pictures that Nextcloud can't show by itself: camera RAW, Photoshop, OpenEXR, FITS, JPEG XL, AVIF, JPEG 2000, JPEG XR, DICOM, Radiance HDR, TGA, QOI, DDS, SGI. They open in the Viewer, and "Save as" turns them into JPEG, PNG, WebP, AVIF or TIFF. HEIC is added if your dfv-server opens it.

Files are sent to the address that you give, and nowhere else. Without an address the app does nothing.

## Setting it up

1. Start dfv-server where Nextcloud can reach it.
2. Put this folder (`dfv_previews`) into Nextcloud's `custom_apps`, and switch the app on: `occ app:enable dfv_previews`.
3. In the administration settings, under "Deep Field Previews", enter the address (`http://dfv-server:8790`) and the token. Or:

       occ config:app:set dfv_previews url --value=http://dfv-server:8790
       occ config:app:set dfv_previews token --value=THE_TOKEN --sensitive

4. Open the overview of the administration settings, or run `occ dfv_previews:check`. Both ask the server at once what it opens and say what is wrong if it doesn't answer. Otherwise the next background job does it.

Files that are already there get their types in the next background job (`occ dfv_previews:check` does that at once, too). On a large Nextcloud this takes a while, as the whole table of files is gone through once for each new ending.

### On Nextcloud All-in-One

Not tried yet. The plan: a container of its own beside AIO's, in AIO's network and without a published port. AIO neither starts, updates nor backs it up.

    export DFV_SERVER_TOKEN=$(openssl rand -hex 24)
    docker run -d --name dfv-server --network nextcloud-aio --restart unless-stopped \
      --read-only --cap-drop ALL --security-opt no-new-privileges \
      --memory 3g --memory-swap 3g --pids-limit 512 \
      -v dfv-work:/work -e DFV_SERVER_TOKEN dfv-server:1.0.0

The address is then `http://dfv-server:8790`. What the options mean is in [dfv-server's documentation](../../../docs/SERVER.md). Keep AIO's Imaginary switched on if your dfv-server doesn't open HEIC: otherwise iPhone photos have no previews.

## Good to know

- **Ordinary pictures** (JPEG, PNG, GIF, WebP, BMP, TIFF) stay with Nextcloud or Imaginary, unless you switch them over in the settings.
- Nextcloud asks an app for one large preview of each file and makes the small ones from it by itself.
- Previews that exist are kept. To have them made again: `occ preview:cleanup`.
- **Files that can't be read** are left alone for a day, or an hour if it was for lack of time or memory. If the server isn't there, it isn't asked again for 30 seconds. Then the next provider has its turn.
- Files above 250 MB aren't sent (a setting), nor those above dfv-server's own limit. For "Save as" Nextcloud's `max_file_conversion_filesize` counts as well: 100 MB, unless you change it.
- Four endings are **not** taught to Nextcloud, as they mostly belong to something else: `.fit` (sports watches), `.raw`, `.rgb`, `.bw`. If yours are pictures, name them in `config/mimetypemapping.json`. What stands there goes before what this app says.
- "Save as" AVIF takes the most memory. With 2 GB for dfv-server's container a camera file of 32 megapixels was refused, with 3 GB it went. The message says so, and the other four formats work.
- When the app is removed, files keep the types they got. That does no harm. Its settings stay too, the token (encrypted) among them, and are there again if the app comes back. To delete one: `occ config:app:delete dfv_previews token`.
- If Nextcloud uses a proxy (`proxy` in `config.php`), name dfv-server in `proxyexclude`.

## Tests

`tests/run.py` starts Nextcloud containers of its own (SQLite with Apache, MariaDB with Apache, PostgreSQL with php-fpm and nginx), tries everything and removes them again: also local external storage, team folders (fetched from the app store), an update over itself and the removal. It needs Docker and Python.

    python tests/make_pictures.py DFV FOLDER_WITH_CAMERA_FILES pictures
    python tests/run.py --pictures pictures --dfv DFV --viewer            # with a stand-in for dfv-server
    DFV_SERVER_TOKEN=... python tests/run.py --pictures pictures --viewer http://host.docker.internal:8790

`DFV` is the Linux program of Deep Field Viewer. The last line is for a real dfv-server, with its address as the argument; `--join NAME` is for one that runs in a container. Give it 3 GB of memory, or saving a large camera file as AVIF fails. `tests/rules.py ADDRESS PICTURE` checks that a server, real or stand-in, keeps the rules that the tests rest on.

## Licence

AGPL-3.0-or-later (`LICENSE`), as it is a Nextcloud app. dfv-server and the rest of this repository are MIT: they only speak to each other over HTTP.
