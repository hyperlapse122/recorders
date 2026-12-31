import hashlib
import io
import json
import unittest
from email.message import Message
from pathlib import Path
from runpy import run_path
from urllib.parse import parse_qs, urlsplit
from urllib.request import HTTPSHandler, build_opener
from urllib.response import addinfourl

mirror = run_path(str(Path(__file__).with_name("mirror-gitlab.py")))


def response(request, data, status=200, **headers):
    message = Message()
    for key, value in headers.items():
        message[key.replace("_", "-")] = value
    body = data if isinstance(data, bytes) else json.dumps(data).encode()
    result = addinfourl(io.BytesIO(body), message, request.full_url, status)
    result.msg = "Test response"
    return result


class ReleaseServers(HTTPSHandler):
    def __init__(self, test):
        super().__init__()
        self.test = test
        self.releases = {}
        self.links = {}
        self.uploads = []
        self.downloads = []
        self.writes = []
        self.redirect_gitlab = False
        self.title = "Original title"
        self.body = "Notes\n"
        self.asset_id = 4
        self.asset_body = b"123"

    def https_open(self, request):
        url = urlsplit(request.full_url)
        headers = {key.lower(): value for key, value in request.header_items()}
        if url.hostname == "cdn.example":
            self.test.assertNotIn("authorization", headers)
            self.test.assertNotIn("private-token", headers)
            self.downloads.append(url.path)
            return response(request, self.asset_body)
        if url.hostname == "github.example":
            self.test.assertEqual(headers.get("authorization"), "Bearer source-token")
            self.test.assertNotIn("private-token", headers)
            return self.github(request, url)
        self.test.assertEqual(url.hostname, "gitlab.example")
        self.test.assertEqual(headers.get("private-token"), "destination-token")
        self.test.assertNotIn("authorization", headers)
        return self.gitlab(request, url)

    def github(self, request, url):
        path = url.path.removeprefix("/repos/example/repo")
        page = parse_qs(url.query).get("page", ["1"])[0]
        if path == "/releases":
            if page == "1":
                return response(
                    request, [{"draft": True, "published_at": None}],
                    Link='<https://github.example/repos/example/repo/releases?page=2>; rel="next"',
                )
            return response(request, [{
                "id": 7, "draft": False, "prerelease": True,
                "published_at": "2026-07-01T00:00:00Z", "tag_name": "releases/v1",
                "name": self.title, "body": self.body,
            }])
        if path == "/releases/7/assets":
            if page == "1":
                return response(
                    request, [{"state": "starter"}],
                    Link='<https://github.example/repos/example/repo/releases/7/assets?page=2>; rel="next"',
                )
            return response(request, [{
                "id": self.asset_id, "state": "uploaded", "name": "build.zip",
                "size": len(self.asset_body),
                "digest": "sha256:" + hashlib.sha256(self.asset_body).hexdigest(),
            }])
        self.test.assertEqual(path, f"/releases/assets/{self.asset_id}")
        self.test.assertEqual(request.get_header("Accept"), "application/octet-stream")
        return response(request, b"", 302, Location=f"https://cdn.example/{self.asset_id}")

    def gitlab(self, request, url):
        if self.redirect_gitlab:
            return response(request, b"", 302, Location="https://cdn.example/redirect")
        base = "/api/v4/projects/namespace%2Frepo"
        self.test.assertTrue(url.path.startswith(base + "/"))
        path = url.path.removeprefix(base)
        method = request.get_method()
        release = "/releases/releases%2Fv1"
        links = f"{release}/assets/links"
        if method == "GET":
            if path == release:
                return response(request, self.releases.get(release), 200 if self.releases else 404)
            self.test.assertEqual(path, links)
            page = parse_qs(url.query)["page"][0]
            if page == "1":
                return response(request, [{"id": 1, "name": "manual"}], X_Next_Page="2")
            return response(request, list(self.links.values()))

        self.writes.append((method, path))
        if path == "/uploads":
            packet = request.data.read()
            boundary = request.get_header("Content-type").split("boundary=")[1].encode()
            self.test.assertEqual(len(packet), int(request.get_header("Content-length")))
            prefix, attachment = packet.split(b"\r\n\r\n", 1)
            self.test.assertIn(b'name="file"; filename="build.zip"', prefix)
            self.test.assertEqual(attachment, self.asset_body + b"\r\n--" + boundary + b"--\r\n")
            upload_path = f"/-/project/12/uploads/{len(self.uploads)}/build.zip"
            self.uploads.append(upload_path)
            return response(request, {"full_path": upload_path}, 201)
        data = json.loads(request.data)
        if path in ("/releases", release):
            self.releases[release] = data
        else:
            self.test.assertIn((method, path), (("POST", links), ("PUT", f"{links}/2")))
            link = data | {
                "id": 2,
                "direct_asset_url": "https://gitlab.example/namespace/repo/-/releases/"
                "releases%2Fv1/downloads" + data["direct_asset_path"],
            }
            self.links[data["name"]] = link
        return response(request, data)


class MirrorTests(unittest.TestCase):
    def setUp(self):
        self.servers = ReleaseServers(self)
        opener = build_opener(mirror["NoRedirect"](), self.servers)
        self.github = mirror["API"](
            opener, "https://github.example/repos/example/repo",
            {"Authorization": "Bearer source-token"}, "GitHub",
        )
        self.gitlab = mirror["API"](
            opener, "https://gitlab.example/api/v4/projects/namespace%2Frepo",
            {"PRIVATE-TOKEN": "destination-token"}, "GitLab",
        )

    def reconcile(self):
        mirror["sync_releases"](self.github, self.gitlab, "https://gitlab.example")

    def test_published_release_and_paginated_assets_converge(self):
        release = "/releases/releases%2Fv1"
        links = f"{release}/assets/links"
        self.reconcile()
        self.assertEqual(self.servers.releases, {release: {
            "tag_name": "releases/v1", "name": "Original title", "description": "Notes\n",
            "released_at": "2026-07-01T00:00:00Z",
        }})
        self.assertEqual(self.servers.writes, [
            ("POST", "/releases"), ("POST", "/uploads"), ("POST", links),
        ])
        self.assertEqual(
            self.servers.links["build.zip"]["url"],
            "https://gitlab.example/-/project/12/uploads/0/build.zip",
        )

        self.servers.writes.clear()
        self.reconcile()
        self.assertEqual(self.servers.writes, [])
        self.assertEqual(self.servers.downloads, ["/4"])

        self.servers.title = "Edited title"
        self.servers.body = "Edited notes"
        self.servers.asset_id = 5
        self.servers.asset_body = b"456"
        self.reconcile()
        self.assertEqual(self.servers.writes, [
            ("PUT", release), ("POST", "/uploads"), ("PUT", f"{links}/2"),
        ])
        self.assertEqual(self.servers.releases[release], {
            "name": "Edited title", "description": "Edited notes",
        })
        self.assertEqual(self.servers.downloads, ["/4", "/5"])
        self.assertEqual(
            self.servers.links["build.zip"]["url"],
            "https://gitlab.example/-/project/12/uploads/1/build.zip",
        )

    def test_rejects_gitlab_redirects(self):
        self.servers.redirect_gitlab = True
        with self.assertRaisesRegex(mirror["MirrorError"], "GitLab GET returned HTTP 302"):
            self.reconcile()
        self.assertEqual(self.servers.downloads, [])
        self.assertEqual(self.servers.writes, [])


if __name__ == "__main__":
    unittest.main()
