# Security

Please report holes in private: on GitHub, under "Security" of https://github.com/Lilmill2000/deep-field-viewer, "Report a vulnerability". Not in a public issue.

What the app does about the usual dangers:

- **Made-up picture files** are never opened in PHP. They go to dfv-server, which opens each in a process of its own that is locked in. The overview of the administration settings says so if that lock isn't whole. What comes back is accepted only as JPEG, PNG or WebP. (For its small sizes Nextcloud then opens that answer itself.)
- **The address** can only be set by administrators. Any address is allowed, also in your own network, as that is where dfv-server belongs. Redirections aren't followed.
- **The token** is stored encrypted, never shown again in the settings, and never written to the log. Between Nextcloud and dfv-server it travels as plain text if the address begins with `http://`. Use a network of your own (a Docker network, for instance), or HTTPS through a reverse proxy.
- **What the server is told**: the file, its type and its ending. Not its name, its folder or whose it is.
- **Types**: dfv-server's list decides which endings get a type, but only picture types are accepted, and never SVG, so that a wrong server can't make Nextcloud hand out files as web pages.
