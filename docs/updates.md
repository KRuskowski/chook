# Updates

How chook finds out about new versions.

## The daily look for a new version

Once a day, when you start a chat in the terminal, chook asks GitHub whether a newer release is out. If there is one, a line under the banner says so:

```
chook 0.2.0 is out (you have 0.1.0): https://github.com/KRuskowski/chook/releases/tag/v0.2.0
```

The desktop app shows the same as a small notice. chook does not install anything by itself yet.

**When it asks.** At most once every 24 hours, counted from the last attempt, whether GitHub answered or not (so a computer without a network connection does not try at every start). The answer is kept in `update-check.json` in chook's data folder (`~/.local/share/chook` on Linux, `%APPDATA%\chook` on Windows), so the line also appears on later starts without asking again. The look runs in the background: the chat starts at once, and chook gives up after two seconds when GitHub does not answer. A failed look is silent.

**When it does not ask:**

- `check = false` under `[updates]` in the config file:

  ```toml
  [updates]
  check = false
  ```

- the environment variable `CHOOK_NO_UPDATE_CHECK=1` (any value except empty, `0` or `false`);
- in CI (the `CI` variable is set, as in GitHub Actions, GitLab CI and most others);
- when chook does not run in a terminal: a question on the command line (`chook "question"`), piped input or output, scripts;
- in helper agents;
- in `chook serve`, unless the program that drives it asks for it (the desktop app does; see [protocol.md](protocol.md)).

**What is sent.** One HTTPS request to `api.github.com`, for `/repos/KRuskowski/chook/releases/latest`, and nothing else. It carries only what HTTP needs: the header `User-Agent: chook` (GitHub refuses requests without one), `Accept`, and after the first time the `ETag` GitHub sent with its last answer (the same for everybody; it lets GitHub answer "unchanged" without counting the request against its limit of 60 requests an hour per address). No version number, no identifier, no cookie, no key. GitHub sees your IP address, as with any visit to a web page. A proxy set in `HTTPS_PROXY` is used, as for all of chook's connections.

**In the sandbox.** A chat with the file tools is locked into the project folder, and on Linux its network may be limited to the provider's port. The look is then made by chook's supervisor, the small helper process outside the lock that already writes your config and starts your editor; it takes no input for this, so it can only ever ask GitHub that one question. A chat without file tools asks itself.

GitHub's `releases/latest` never names a draft or a pre-release, so you hear about releases only once they are published.
