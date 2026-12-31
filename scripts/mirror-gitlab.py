#!/usr/bin/env python3
"""Mirror GitHub main, tags, and published releases to GitLab."""

import base64
import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
import uuid
from http.client import HTTPException
from urllib.error import HTTPError
from urllib.parse import quote, urljoin, urlsplit
from urllib.request import HTTPRedirectHandler, Request, build_opener


class MirrorError(Exception):
    pass


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def https_url(url):
    parts = urlsplit(url)
    if (
        parts.scheme != "https"
        or not parts.hostname
        or parts.username is not None
        or any(char.isspace() or ord(char) < 32 or char == "\\" for char in url)
    ):
        raise MirrorError("Expected an HTTPS URL without credentials.")
    return parts


def open_request(opener, request, operation, *, missing_ok=False, redirect_ok=False):
    try:
        return opener.open(request, timeout=120)
    except HTTPError as error:
        if missing_ok and error.code == 404:
            error.close()
            return None
        if redirect_ok and error.code in (301, 302, 303, 307, 308):
            return error
        error.close()
        raise MirrorError(f"{operation} returned HTTP {error.code}.") from None
    except OSError:
        raise MirrorError(f"{operation} failed to connect or transfer data.") from None


class API:
    def __init__(self, opener, base, headers, service):
        self.opener = opener
        self.base = base
        self.headers = headers
        self.service = service

    def request(self, method, endpoint, *, data=None, headers=None, missing_ok=False):
        request = Request(
            self.base + endpoint,
            data=data,
            headers=self.headers | (headers or {}),
            method=method,
        )
        return open_request(
            self.opener, request, f"{self.service} {method}", missing_ok=missing_ok
        )

    def json(self, method, endpoint, payload=None, *, missing_ok=False):
        data = None if payload is None else json.dumps(payload).encode()
        response = self.request(
            method,
            endpoint,
            data=data,
            headers={"Content-Type": "application/json"} if data is not None else None,
            missing_ok=missing_ok,
        )
        if response is not None:
            with response:
                return json.load(response)
        return None

    def pages(self, endpoint):
        page = 1
        while True:
            with self.request("GET", f"{endpoint}?per_page=100&page={page}") as response:
                items = json.load(response)
                has_next = any(
                    'rel="next"' in link for link in response.headers.get_all("Link", [])
                ) or bool(response.headers.get("X-Next-Page"))
            if not isinstance(items, list):
                raise MirrorError(f"{self.service} returned an invalid list.")
            yield from items
            if not has_next and len(items) < 100:
                return
            page += 1


def push_refs(url, username, token):
    auth = base64.b64encode(f"{username}:{token}".encode()).decode()
    env = os.environ | {
        "GIT_CONFIG_COUNT": "3",
        "GIT_CONFIG_KEY_0": "http.extraHeader",
        "GIT_CONFIG_VALUE_0": f"Authorization: Basic {auth}",
        "GIT_CONFIG_KEY_1": "http.followRedirects",
        "GIT_CONFIG_VALUE_1": "false",
        "GIT_CONFIG_KEY_2": "credential.helper",
        "GIT_CONFIG_VALUE_2": "",
        "GIT_TERMINAL_PROMPT": "0",
    }
    result = subprocess.run(
        ["git", "push", "--tags", "--", url, "refs/heads/main:refs/heads/main"],
        env=env,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    if result.returncode:
        raise MirrorError(
            f"GitLab rejected the push or could not be reached (git exit {result.returncode})."
        )


def download_asset(github, endpoint):
    url = github.base + endpoint
    headers = github.headers | {"Accept": "application/octet-stream"}
    for _ in range(6):
        response = open_request(
            github.opener,
            Request(url, headers=headers),
            "GitHub release asset download",
            redirect_ok=True,
        )
        if response.status == 200:
            return response
        with response:
            location = response.headers.get("Location")
        if not location:
            raise MirrorError("GitHub asset download returned an invalid redirect.")
        url = urljoin(url, location)
        https_url(url)
        headers = {}
    raise MirrorError("GitHub asset download exceeded the redirect limit.")


def upload_asset(github, gitlab, asset, filename):
    boundary = uuid.uuid4().hex
    prefix = (
        f"--{boundary}\r\n"
        f'Content-Disposition: form-data; name="file"; filename="{filename}"\r\n'
        "Content-Type: application/octet-stream\r\n\r\n"
    ).encode()
    digest = hashlib.sha256()
    size = 0
    with tempfile.TemporaryFile() as form:
        form.write(prefix)
        with download_asset(github, f"/releases/assets/{int(asset['id'])}") as source:
            while chunk := source.read(1024 * 1024):
                size += len(chunk)
                if size > asset["size"]:
                    raise MirrorError("Downloaded asset exceeds its GitHub size.")
                digest.update(chunk)
                form.write(chunk)
        if size != asset["size"] or (
            asset.get("digest") and asset["digest"] != f"sha256:{digest.hexdigest()}"
        ):
            raise MirrorError("Downloaded asset does not match its GitHub size or digest.")
        form.write(f"\r\n--{boundary}--\r\n".encode())
        content_length = str(form.tell())
        form.seek(0)
        with gitlab.request(
            "POST",
            "/uploads",
            data=form,
            headers={
                "Content-Type": f"multipart/form-data; boundary={boundary}",
                "Content-Length": content_length,
            },
        ) as response:
            return json.load(response)["full_path"]


def sync_assets(github, gitlab, gitlab_origin, release_id, release_endpoint):
    links_endpoint = f"{release_endpoint}/assets/links"
    links = {link["name"]: link for link in gitlab.pages(links_endpoint)}
    for asset in github.pages(f"/releases/{int(release_id)}/assets"):
        if asset["state"] != "uploaded":
            continue
        name = asset["name"]
        filename = re.sub(r"[^A-Za-z0-9._-]", "_", name).lstrip(".") or "asset"
        identity = json.dumps([asset["id"], asset["size"], asset.get("digest"), name])
        fingerprint = hashlib.sha256(identity.encode()).hexdigest()
        direct_path = f"/github-assets/{fingerprint}/{filename}"
        link = links.get(name)
        if link and urlsplit(link.get("direct_asset_url") or "").path.endswith(
            f"/downloads{direct_path}"
        ):
            continue

        upload_path = upload_asset(github, gitlab, asset, filename)
        upload_url = urljoin(f"{gitlab_origin}/", upload_path)
        if https_url(upload_url).netloc != urlsplit(gitlab_origin).netloc:
            raise MirrorError("GitLab returned an upload URL outside its origin.")
        payload = {"name": name, "url": upload_url, "direct_asset_path": direct_path}
        if link:
            gitlab.json("PUT", f"{links_endpoint}/{int(link['id'])}", payload)
        else:
            gitlab.json("POST", links_endpoint, payload)


def sync_releases(github, gitlab, gitlab_origin):
    for release in github.pages("/releases"):
        if release["draft"] or not release["published_at"]:
            continue
        tag = release["tag_name"]
        endpoint = f"/releases/{quote(tag, safe='')}"
        desired = {"name": release["name"] or tag, "description": release["body"] or ""}
        current = gitlab.json("GET", endpoint, missing_ok=True)
        if current is None:
            gitlab.json(
                "POST", "/releases",
                desired | {"tag_name": tag, "released_at": release["published_at"]},
            )
        elif any((current.get(key) or "") != value for key, value in desired.items()):
            gitlab.json("PUT", endpoint, desired)
        sync_assets(github, gitlab, gitlab_origin, release["id"], endpoint)


def main():
    url = os.environ["MIRROR_REPOSITORY_URL"]
    parts = https_url(url)
    if (
        not re.fullmatch(r"(?:/[A-Za-z0-9_.-]+){2,}\.git", parts.path)
        or parts.query
        or parts.fragment
        or any(segment in (".", "..") for segment in parts.path.split("/"))
    ):
        raise MirrorError("MIRROR_REPOSITORY_URL must be a GitLab HTTPS .git clone URL.")
    username = os.environ["MIRROR_USERNAME"]
    token = os.environ["MIRROR_TOKEN"]
    gh_token = os.environ["GH_TOKEN"]
    if not all((username, token, gh_token)):
        raise MirrorError("GitHub and GitLab credentials must be configured.")

    opener = build_opener(NoRedirect())
    project = quote(parts.path[1:-4], safe="")
    origin = f"https://{parts.netloc}"
    github_api = os.environ["GITHUB_API_URL"].rstrip("/")
    https_url(github_api)
    github = API(
        opener,
        f"{github_api}/repos/{os.environ['GITHUB_REPOSITORY']}",
        {"Authorization": f"Bearer {gh_token}", "Accept": "application/vnd.github+json"},
        "GitHub",
    )
    gitlab = API(
        opener, f"{origin}/api/v4/projects/{project}", {"PRIVATE-TOKEN": token}, "GitLab"
    )
    push_refs(url, username, token)
    sync_releases(github, gitlab, origin)
    print("Mirrored GitHub refs and published releases to GitLab.")


if __name__ == "__main__":
    try:
        main()
    except MirrorError as error:
        sys.exit(str(error))
    except (OSError, ValueError, KeyError, TypeError, AttributeError, HTTPException):
        sys.exit("Mirror configuration, API response, or asset transfer was invalid.")
