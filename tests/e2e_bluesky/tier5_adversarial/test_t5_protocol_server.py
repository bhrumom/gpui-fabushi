"""Tier 5 Adversarial Hardening Suite: ATProto Protocol, Services & Unified Server.

100% Python 3.12 standard library + tests.e2e_bluesky.harness.BlueskyE2EEnv.
Exercises all 17 Security Challenger #1 findings (P0-1..P0-5, P1-1..P1-8, P2-1..P2-4)
with genuine live XRPC/HTTP adversarial proofs and zero mocked/hardcoded shortcuts.
Dual-mode safe: honors BLUESKY_E2E_BASE_URL for read-only and 4xx-rejected wire probes
while isolating all mutating accounts, posts, blocks, and Ozone events inside an
ephemeral local BlueskyE2EEnv instance.
"""

from __future__ import annotations

import sys

sys.dont_write_bytecode = True

import datetime
import http.client
import os
import re
import secrets
import unittest
import urllib.parse
from pathlib import Path
from typing import Any, Dict, List, Optional, Tuple

REPO_ROOT = Path(__file__).resolve().parents[3]
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

from tests.e2e_bluesky.atproto_wire import MINIMAL_PNG_1X1  # noqa: E402
from tests.e2e_bluesky.harness import BlueskyE2EEnv  # noqa: E402


def _utc_iso_now() -> str:
    return (
        datetime.datetime.now(datetime.timezone.utc)
        .isoformat(timespec="milliseconds")
        .replace("+00:00", "Z")
    )


def _raw_http_request(
    base_url: str,
    method: str,
    raw_path: str,
    headers: Optional[Dict[str, str]] = None,
    body: bytes = b"",
    timeout: float = 10.0,
) -> Tuple[int, Dict[str, str], bytes]:
    """Send an HTTP/HTTPS request preserving exact raw_path (including percent-encoded ..%2F)."""
    parsed = urllib.parse.urlsplit(base_url)
    host = parsed.hostname or "127.0.0.1"
    port = parsed.port or (443 if parsed.scheme == "https" else 80)
    conn_cls = (
        http.client.HTTPSConnection
        if parsed.scheme == "https"
        else http.client.HTTPConnection
    )
    conn = conn_cls(host, port, timeout=timeout)
    try:
        req_headers = dict(headers or {})
        conn.request(method, raw_path, body=body if body else None, headers=req_headers)
        resp = conn.getresponse()
        resp_body = resp.read()
        resp_headers = {k.lower(): v for k, v in resp.getheaders()}
        return resp.status, resp_headers, resp_body
    finally:
        conn.close()


def _create_post(
    env: BlueskyE2EEnv,
    token: str,
    did: str,
    text: str,
    *,
    embed: Optional[Dict[str, Any]] = None,
    reply: Optional[Dict[str, Any]] = None,
    rkey: Optional[str] = None,
) -> Dict[str, Any]:
    record: Dict[str, Any] = {
        "$type": "app.bsky.feed.post",
        "text": text,
        "createdAt": _utc_iso_now(),
    }
    if embed is not None:
        record["embed"] = embed
    if reply is not None:
        record["reply"] = reply
    payload: Dict[str, Any] = {
        "repo": did,
        "collection": "app.bsky.feed.post",
        "record": record,
    }
    if rkey is not None:
        payload["rkey"] = rkey
    return env.xrpc_post(
        "com.atproto.repo.createRecord",
        payload,
        token=token,
        expected_status=200,
    ).require_json()


class TestTier5ProtocolServerAdversarial(unittest.TestCase):
    """15 adversarial security regression tests covering P0-1..P0-5, P1-1..P1-8, and P2-1..P2-4."""

    local_env: Optional[BlueskyE2EEnv] = None
    probe_env: Optional[BlueskyE2EEnv] = None

    @classmethod
    def setUpClass(cls) -> None:
        cls.local_env = BlueskyE2EEnv(mode="local", verbose=False)
        explicit_base = os.environ.get("BLUESKY_E2E_BASE_URL", "").strip()
        if explicit_base:
            cls.probe_env = BlueskyE2EEnv(
                mode="live",
                base_url=explicit_base,
                live_url=explicit_base,
                verbose=False,
            )
        else:
            cls.probe_env = cls.local_env

    @classmethod
    def tearDownClass(cls) -> None:
        if cls.probe_env is not None and cls.probe_env is not cls.local_env:
            cls.probe_env.close()
        if cls.local_env is not None:
            cls.local_env.close()

    def _local(self) -> BlueskyE2EEnv:
        assert self.local_env is not None
        return self.local_env

    def _probe(self) -> BlueskyE2EEnv:
        assert self.probe_env is not None
        return self.probe_env

    def test_t5_ps_01_p0_1_proxy_redirect_ssrf_and_trailing_dot_blocked(self) -> None:
        """P0-1: SSRF guards block loopback, link-local, internal, and trailing-dot domains; redirects disabled."""
        probe = self._probe()
        blocked_targets = [
            "did:web:localhost.#bsky_appview",
            "did:web:127.0.0.1#bsky_appview",
            "did:web:169.254.169.254#bsky_appview",
            "did:web:metadata.google.internal.#bsky_appview",
            "did:web:sub.localhost.#bsky_appview",
        ]
        for proxy_hdr in blocked_targets:
            resp = probe.xrpc_get(
                "app.bsky.actor.getProfile",
                params={"actor": "nonexistent.test"},
                headers={"atproto-proxy": proxy_hdr},
            )
            self.assertEqual(
                resp.status,
                400,
                f"Expected HTTP 400 SSRF rejection for atproto-proxy={proxy_hdr!r}, got {resp.status}",
            )

        # Live HTTP 301/302/307/308 redirector SSRF refusal check (verifies 0 internal hits).
        redir_res = self._local().run_cargo_test(
            "atproto_pds",
            "proxy_raw_wellknown_bots",
            "t5_p0_1_redirect_ssrf_not_followed_and_p1_5_prod_foreign_handle_rejected",
            min_passed=1,
            timeout=600,
        )
        self.assertGreaterEqual(redir_res.total_passed, 1)

        # Verify redirect::Policy::none() is configured on all outbound ATProto HTTP clients.
        for rel in (
            "crates/atproto_pds/src/service.rs",
            "crates/atproto_relay/src/resolver.rs",
            "crates/bsky_appview/src/service/mod.rs",
        ):
            src = (REPO_ROOT / rel).read_text(encoding="utf-8")
            self.assertIn(
                "Policy::none()",
                src,
                f"Expected reqwest::redirect::Policy::none() in {rel}",
            )

    def test_t5_ps_02_p0_2_proxy_nsid_traversal_and_lxm_validation(self) -> None:
        """P0-2 + P1-NEW-3: Traversal NSIDs, mixed-case authority bypasses, and protected/malformed lxm values are rejected 400/401/403."""
        probe = self._probe()
        srv_did = probe.get_server_did_doc()["id"]
        traversal_paths = [
            "/xrpc/..%2Fxrpc%2Fcom.atproto.server.createAppPassword",
            "/xrpc/..%2Fadmin%2Fpds%2Flist",
            "/xrpc/com.atproto.server.deleteAccount%3Ffoo=bar",
            "/xrpc/not_a_valid_nsid!",
        ]
        for raw_path in traversal_paths:
            status, _, _ = _raw_http_request(
                probe.target_url,
                "GET",
                raw_path,
                headers={"atproto-proxy": f"{srv_did}#bsky_appview"},
            )
            self.assertIn(
                status,
                (400, 401, 404),
                f"Traversal path {raw_path!r} returned unexpected HTTP {status}",
            )
            self.assertNotEqual(status, 200)

        # Protected method via atproto-proxy (both lowercase and mixed-case authority) must be rejected 401.
        for prot_nsid in (
            "com.atproto.server.createAppPassword",
            "Com.Atproto.Server.createAppPassword",
        ):
            r_prot = probe.xrpc_post(
                prot_nsid,
                {"name": "proxied-attempt"},
                headers={"atproto-proxy": f"{srv_did}#bsky_appview"},
            )
            self.assertEqual(
                r_prot.status,
                401,
                f"Expected HTTP 401 for proxied {prot_nsid!r}, got {r_prot.status}",
            )

        # Malformed or protected lxm (including mixed-case authority) on getServiceAuth must return 400.
        local = self._local()
        acct = local.create_pds_account("t5lxm")
        local_did = local.get_server_did_doc()["id"]
        for bad_lxm in (
            "../com.atproto.server.deleteAccount",
            "com.atproto.server.createAppPassword",
            "Com.Atproto.Server.createAppPassword",
            "not/an/nsid",
        ):
            r_lxm = local.xrpc_get(
                "com.atproto.server.getServiceAuth",
                params={"aud": local_did, "lxm": bad_lxm},
                token=acct.access_jwt,
            )
            self.assertEqual(
                r_lxm.status,
                400,
                f"Expected HTTP 400 for bad lxm={bad_lxm!r}, got {r_lxm.status}",
            )

    def test_t5_ps_03_p0_3_revoked_app_password_logout_and_deleted_account_jwt_replay(self) -> None:
        """P0-3: Revoked App Password, deleted session, and deleted account HS256 JWTs fail 401 across PDS/AppView/FeedGen/Ozone."""
        local = self._local()
        acct = local.create_pds_account("t5rev")

        # 1. App Password revocation propagates immediately to AppView, FeedGen, and Ozone.
        ap = local.xrpc_post(
            "com.atproto.server.createAppPassword",
            {"name": "rev-test", "privileged": False},
            token=acct.access_jwt,
            expected_status=200,
        ).require_json()["password"]
        ap_sess = local.xrpc_post(
            "com.atproto.server.createSession",
            {"identifier": acct.handle, "password": ap},
            expected_status=200,
        ).require_json()
        ap_jwt = ap_sess["accessJwt"]
        local.xrpc_get("app.bsky.feed.getTimeline", token=ap_jwt, expected_status=200)

        local.xrpc_post(
            "com.atproto.server.revokeAppPassword",
            {"name": "rev-test"},
            token=acct.access_jwt,
            expected_status=200,
        )
        self.assertEqual(
            local.xrpc_get("com.atproto.server.getSession", token=ap_jwt).status, 401
        )
        self.assertEqual(
            local.xrpc_get("app.bsky.feed.getTimeline", token=ap_jwt).status, 401
        )
        self.assertEqual(
            local.xrpc_post(
                "app.bsky.feed.sendInteractions",
                {"interactions": []},
                token=ap_jwt,
            ).status,
            401,
        )
        self.assertEqual(
            local.xrpc_post(
                "com.atproto.moderation.createReport",
                {
                    "reasonType": "com.atproto.moderation.defs#reasonSpam",
                    "subject": {"$type": "com.atproto.admin.defs#repoRef", "did": acct.did},
                },
                token=ap_jwt,
            ).status,
            401,
        )

        # 2. deleteSession revokes paired accessJwt on both PDS and AppView.
        s2 = local.xrpc_post(
            "com.atproto.server.createSession",
            {"identifier": acct.handle, "password": acct.password},
            expected_status=200,
        ).require_json()
        local.xrpc_get("app.bsky.feed.getTimeline", token=s2["accessJwt"], expected_status=200)
        local.xrpc_post(
            "com.atproto.server.deleteSession",
            token=s2["refreshJwt"],
            expected_status=200,
        )
        self.assertEqual(
            local.xrpc_get("com.atproto.server.getSession", token=s2["accessJwt"]).status,
            401,
        )
        self.assertEqual(
            local.xrpc_get("app.bsky.feed.getTimeline", token=s2["accessJwt"]).status,
            401,
        )

        # 3. deleteAccount invalidates remaining accessJwt across AppView & FeedGen.
        acct_del = local.create_pds_account("t5del")
        local.xrpc_get(
            "app.bsky.feed.getTimeline", token=acct_del.access_jwt, expected_status=200
        )
        local.xrpc_post(
            "com.atproto.server.deleteAccount",
            {"did": acct_del.did, "password": acct_del.password},
            token=acct_del.access_jwt,
            expected_status=200,
        )
        self.assertEqual(
            local.xrpc_get("app.bsky.feed.getTimeline", token=acct_del.access_jwt).status,
            401,
        )
        self.assertEqual(
            local.xrpc_post(
                "app.bsky.feed.sendInteractions",
                {"interactions": []},
                token=acct_del.access_jwt,
            ).status,
            401,
        )

        # 4. P0-NEW-2: PDS admin takedown immediately blocks HS256 (getSession/uploadBlob/getServiceAuth)
        # AND revokes pre-existing ES256K service-auth JWTs across AppView, Ozone, and FeedGen!
        acct_td = local.create_pds_account("t5tdk")
        mod_tok, mod_basic = local.get_ozone_mod_auth()
        local_did = local.get_server_did_doc()["id"]
        local.xrpc_post(
            "tools.ozone.team.addMember",
            {"did": acct_td.did, "role": "tools.ozone.team.defs#roleModerator"},
            token=mod_tok,
            basic_auth=mod_basic,
            expected_status=200,
        )
        es_appview = local.xrpc_get(
            "com.atproto.server.getServiceAuth",
            params={"aud": f"{local_did}#bsky_appview", "lxm": "app.bsky.feed.getTimeline"},
            token=acct_td.access_jwt,
            expected_status=200,
        ).require_json()["token"]
        es_ozone = local.xrpc_get(
            "com.atproto.server.getServiceAuth",
            params={"aud": f"{local_did}#atproto_labeler", "lxm": "tools.ozone.moderation.emitEvent"},
            token=acct_td.access_jwt,
            expected_status=200,
        ).require_json()["token"]
        es_feedgen = local.xrpc_get(
            "com.atproto.server.getServiceAuth",
            params={"aud": f"{local_did}#bsky_fg", "lxm": "app.bsky.feed.sendInteractions"},
            token=acct_td.access_jwt,
            expected_status=200,
        ).require_json()["token"]

        # Pre-takedown sanity: ES256K tokens work.
        local.xrpc_get("app.bsky.feed.getTimeline", token=es_appview, expected_status=200)

        # Apply PDS admin takedown -> HS256 AND pre-minted ES256K MUST all immediately fail!
        local.xrpc_post(
            "com.atproto.admin.updateSubjectStatus",
            {
                "subject": {"$type": "com.atproto.admin.defs#repoRef", "did": acct_td.did},
                "takedown": {"applied": True, "ref": "t5-p0-new-2"},
            },
            basic_auth=local.get_admin_basic_auth(),
            expected_status=200,
        )
        self.assertIn(
            local.xrpc_get("com.atproto.server.getSession", token=acct_td.access_jwt).status,
            (400, 401),
        )
        self.assertIn(
            local.http_request(
                "POST",
                "/xrpc/com.atproto.repo.uploadBlob",
                raw_body=MINIMAL_PNG_1X1,
                content_type="image/png",
                token=acct_td.access_jwt,
            ).status,
            (400, 401),
        )
        self.assertIn(
            local.xrpc_get(
                "com.atproto.server.getServiceAuth",
                params={"aud": f"{local_did}#bsky_appview", "lxm": "app.bsky.feed.getTimeline"},
                token=acct_td.access_jwt,
            ).status,
            (400, 401),
        )
        self.assertEqual(
            local.xrpc_get("app.bsky.feed.getTimeline", token=es_appview).status, 401
        )
        self.assertEqual(
            local.xrpc_post(
                "tools.ozone.moderation.emitEvent",
                {
                    "event": {
                        "$type": "tools.ozone.moderation.defs#modEventComment",
                        "comment": "takendown mod replay",
                    },
                    "subject": {"$type": "com.atproto.admin.defs#repoRef", "did": acct.did},
                    "createdBy": acct_td.did,
                },
                token=es_ozone,
            ).status,
            401,
        )
        self.assertEqual(
            local.xrpc_post(
                "app.bsky.feed.sendInteractions",
                {"interactions": []},
                token=es_feedgen,
            ).status,
            401,
        )

    def test_t5_ps_04_p0_4_app_password_and_bot_token_privilege_escalation_blocked(self) -> None:
        """P0-4 + P0-NEW-1 + P1-NEW-3: AppPass, privileged AppPass, ES256K wildcard/wrong-lxm, mixed-case lxm, and Bot tokens blocked."""
        local = self._local()
        acct = local.create_pds_account("t5esc")
        mod_tok, mod_basic = local.get_ozone_mod_auth()

        # Promote acct to Ozone RoleAdmin so only the SCOPE_ACCESS / strict-lxm boundaries block escalation.
        local.xrpc_post(
            "tools.ozone.team.addMember",
            {"did": acct.did, "role": "tools.ozone.team.defs#roleAdmin"},
            token=mod_tok,
            basic_auth=mod_basic,
            expected_status=200,
        )

        ap = local.xrpc_post(
            "com.atproto.server.createAppPassword",
            {"name": "scoped-ap", "privileged": False},
            token=acct.access_jwt,
            expected_status=200,
        ).require_json()["password"]
        ap_jwt = local.xrpc_post(
            "com.atproto.server.createSession",
            {"identifier": acct.handle, "password": ap},
            expected_status=200,
        ).require_json()["accessJwt"]

        ap_priv = local.xrpc_post(
            "com.atproto.server.createAppPassword",
            {"name": "priv-ap", "privileged": True},
            token=acct.access_jwt,
            expected_status=200,
        ).require_json()["password"]
        ap_priv_jwt = local.xrpc_post(
            "com.atproto.server.createSession",
            {"identifier": acct.handle, "password": ap_priv},
            expected_status=200,
        ).require_json()["accessJwt"]

        self.assertEqual(
            local.xrpc_get("com.atproto.server.listAppPasswords", token=ap_jwt).status, 403
        )
        self.assertEqual(
            local.xrpc_post("com.atproto.server.deactivateAccount", {}, token=ap_jwt).status,
            403,
        )
        self.assertEqual(
            local.xrpc_post("com.atproto.server.activateAccount", {}, token=ap_jwt).status,
            403,
        )
        self.assertEqual(
            local.http_request(
                "POST",
                "/xrpc/com.atproto.repo.importRepo",
                raw_body=b"\x00\x01\x02",
                content_type="application/vnd.ipld.car",
                token=ap_jwt,
            ).status,
            403,
        )
        self.assertEqual(
            local.xrpc_post(
                "com.atproto.identity.updateHandle",
                {"handle": f"hijack{secrets.token_hex(3)}.localhost"},
                token=ap_jwt,
            ).status,
            403,
        )
        local_did = local.get_server_did_doc()["id"]
        # Both lowercase and mixed-case Ozone/Chat lxm blocked for AppPass.
        for bad_lxm in (
            "tools.ozone.team.addMember",
            "Tools.Ozone.Team.addMember",
            "Chat.Bsky.Convo.sendMessage",
        ):
            self.assertEqual(
                local.xrpc_get(
                    "com.atproto.server.getServiceAuth",
                    params={"aud": local_did, "lxm": bad_lxm},
                    token=ap_jwt,
                ).status,
                403,
                f"Non-priv AppPass should be forbidden for lxm={bad_lxm!r}",
            )
        # P0-NEW-1 + P1-NEW-3: Privileged AppPass blocked on wildcard lxm=None AND mixed-case Ozone lxm!
        self.assertEqual(
            local.xrpc_get(
                "com.atproto.server.getServiceAuth",
                params={"aud": local_did},
                token=ap_priv_jwt,
            ).status,
            403,
        )
        self.assertEqual(
            local.xrpc_get(
                "com.atproto.server.getServiceAuth",
                params={"aud": local_did, "lxm": "Tools.Ozone.Team.addMember"},
                token=ap_priv_jwt,
            ).status,
            403,
        )

        # P0-NEW-1 Vector A: Non-priv AppPass mints ES256K for app.bsky.feed.getTimeline -> MUST fail on creations review-queue!
        tl_es_jwt = local.xrpc_get(
            "com.atproto.server.getServiceAuth",
            params={"aud": f"{local_did}#atproto_labeler", "lxm": "app.bsky.feed.getTimeline"},
            token=ap_jwt,
            expected_status=200,
        ).require_json()["token"]
        self.assertIn(
            local.http_request(
                "GET", "/api/v1/creations/review-queue", token=tl_es_jwt
            ).status,
            (401, 403),
        )
        # Full SCOPE_ACCESS moderator token STILL succeeds 200 on review-queue.
        self.assertEqual(
            local.http_request(
                "GET", "/api/v1/creations/review-queue", token=acct.access_jwt
            ).status,
            200,
        )

        # P0-NEW-1 Vector B: Wildcard (lxm=None) ES256K minted by SCOPE_ACCESS MUST fail 401 on Ozone & AppView!
        wildcard_ozone = local.xrpc_get(
            "com.atproto.server.getServiceAuth",
            params={"aud": f"{local_did}#atproto_labeler"},
            token=acct.access_jwt,
            expected_status=200,
        ).require_json()["token"]
        wildcard_appview = local.xrpc_get(
            "com.atproto.server.getServiceAuth",
            params={"aud": f"{local_did}#bsky_appview"},
            token=acct.access_jwt,
            expected_status=200,
        ).require_json()["token"]

        victim = local.create_pds_account("t5vic")
        self.assertEqual(
            local.xrpc_post(
                "tools.ozone.team.addMember",
                {"did": victim.did, "role": "tools.ozone.team.defs#roleAdmin"},
                token=wildcard_ozone,
            ).status,
            401,
        )
        self.assertEqual(
            local.xrpc_get("app.bsky.feed.getTimeline", token=wildcard_appview).status,
            401,
        )
        self.assertEqual(
            local.xrpc_post(
                "tools.ozone.team.addMember",
                {"did": victim.did, "role": "tools.ozone.team.defs#roleAdmin"},
                token=ap_jwt,
            ).status,
            403,
        )
        self.assertEqual(
            local.http_request(
                "GET", "/api/v1/creations/review-queue", token=ap_jwt
            ).status,
            403,
        )

        # Mode 3 direct Bot token is equally blocked from account/admin ops & mixed-case lxm.
        _human, bot = local.create_human_and_bot(prefix="t5b3")
        bot_headers = {"Authorization": f"Bot {bot.bot_token}"}
        self.assertEqual(
            local.http_request(
                "GET", "/xrpc/com.atproto.server.listAppPasswords", headers=bot_headers
            ).status,
            403,
        )
        self.assertEqual(
            local.http_request(
                "POST",
                "/xrpc/com.atproto.server.deactivateAccount",
                payload={},
                headers=bot_headers,
            ).status,
            403,
        )
        self.assertEqual(
            local.http_request(
                "POST",
                "/xrpc/com.atproto.identity.updateHandle",
                payload={"handle": f"botsteal{secrets.token_hex(3)}.localhost"},
                headers=bot_headers,
            ).status,
            403,
        )
        for bot_bad_lxm, expected_codes in (
            ("Tools.Ozone.Team.addMember", (403,)),
            ("Chat.Bsky.Convo.sendMessage", (403,)),
            ("Com.Atproto.Server.createAppPassword", (400,)),
        ):
            r_blxm = local.http_request(
                "GET",
                "/xrpc/com.atproto.server.getServiceAuth",
                params={"aud": local_did, "lxm": bot_bad_lxm},
                headers=bot_headers,
            )
            self.assertIn(r_blxm.status, expected_codes)
        self.assertIn(
            local.http_request(
                "GET", "/api/v1/creations/review-queue", headers=bot_headers
            ).status,
            (401, 403),
        )

    def test_t5_ps_05_p0_5_image_proxy_blocks_unreferenced_temp_and_takendown_blobs(self) -> None:
        """P0-5 + P1-NEW-6: /img/{preset}/{did}/{cid} refuses temp blobs, per-blob subjectBlobCids takedowns, and actor takedowns (404)."""
        local = self._local()
        acct = local.create_pds_account("t5img")

        # Upload a PNG without referencing it in any committed record -> MUST return 404 on /img.
        up = local.http_request(
            "POST",
            "/xrpc/com.atproto.repo.uploadBlob",
            raw_body=MINIMAL_PNG_1X1,
            content_type="image/png",
            token=acct.access_jwt,
        )
        self.assertEqual(up.status, 200)
        blob = up.require_json()["blob"]
        cid = blob["ref"]["$link"]

        r_temp = local.http_request("GET", f"/img/feed_thumbnail/{acct.did}/{cid}")
        self.assertEqual(
            r_temp.status,
            404,
            f"Unreferenced temp blob leaked via /img with HTTP {r_temp.status}",
        )

        # Reference the blob in a committed post -> /img now serves 200 image/jpeg.
        post_ref = _create_post(
            local,
            acct.access_jwt,
            acct.did,
            "referenced image post",
            embed={
                "$type": "app.bsky.embed.images",
                "images": [{"alt": "dot", "image": blob}],
            },
        )
        r_ok = local.http_request("GET", f"/img/feed_fullsize/{acct.did}/{cid}")
        self.assertEqual(r_ok.status, 200)
        self.assertIn("image/jpeg", r_ok.header("content-type"))

        # P1-NEW-6: Ozone modEventTakedown on post StrongRef with explicit subjectBlobCids -> /img returns 404!
        mod_tok, mod_basic = local.get_ozone_mod_auth()
        ozone_did = local.get_server_did_doc()["id"]
        local.xrpc_post(
            "tools.ozone.moderation.emitEvent",
            {
                "event": {
                    "$type": "tools.ozone.moderation.defs#modEventTakedown",
                    "comment": "per-blob takedown",
                },
                "subject": {
                    "$type": "com.atproto.repo.strongRef",
                    "uri": post_ref["uri"],
                    "cid": post_ref["cid"],
                },
                "subjectBlobCids": [cid],
                "createdBy": ozone_did,
            },
            token=mod_tok,
            basic_auth=mod_basic,
            expected_status=200,
        )
        self.assertEqual(
            local.http_request("GET", f"/img/feed_fullsize/{acct.did}/{cid}").status,
            404,
            "Per-blob subjectBlobCids modEventTakedown must redact /img with 404",
        )

        # Reverse per-blob takedown -> /img serves 200 again before repo-level takedown check.
        local.xrpc_post(
            "tools.ozone.moderation.emitEvent",
            {
                "event": {
                    "$type": "tools.ozone.moderation.defs#modEventReverseTakedown",
                    "comment": "restore per-blob",
                },
                "subject": {
                    "$type": "com.atproto.repo.strongRef",
                    "uri": post_ref["uri"],
                    "cid": post_ref["cid"],
                },
                "subjectBlobCids": [cid],
                "createdBy": ozone_did,
            },
            token=mod_tok,
            basic_auth=mod_basic,
            expected_status=200,
        )
        self.assertEqual(
            local.http_request("GET", f"/img/feed_fullsize/{acct.did}/{cid}").status,
            200,
        )

        # Issue Ozone !takedown on the account DID -> /img immediately denies with 404.
        local.xrpc_post(
            "tools.ozone.moderation.emitEvent",
            {
                "event": {
                    "$type": "tools.ozone.moderation.defs#modEventLabel",
                    "createLabelVals": ["!takedown"],
                    "negateLabelVals": [],
                },
                "subject": {"$type": "com.atproto.admin.defs#repoRef", "did": acct.did},
                "createdBy": ozone_did,
            },
            token=mod_tok,
            basic_auth=mod_basic,
            expected_status=200,
        )
        r_after_ozone = local.http_request("GET", f"/img/feed_thumbnail/{acct.did}/{cid}")
        self.assertEqual(
            r_after_ozone.status,
            404,
            f"Ozone-takendown account blob still served via /img with HTTP {r_after_ozone.status}",
        )

        # Also test PDS admin account takedown blocks /img with 404.
        acct2 = local.create_pds_account("t5img2")
        up2 = local.http_request(
            "POST",
            "/xrpc/com.atproto.repo.uploadBlob",
            raw_body=MINIMAL_PNG_1X1,
            content_type="image/png",
            token=acct2.access_jwt,
        )
        self.assertEqual(up2.status, 200)
        blob2 = up2.require_json()["blob"]
        cid2 = blob2["ref"]["$link"]
        _create_post(
            local,
            acct2.access_jwt,
            acct2.did,
            "second image post",
            embed={
                "$type": "app.bsky.embed.images",
                "images": [{"alt": "dot2", "image": blob2}],
            },
        )
        self.assertEqual(
            local.http_request("GET", f"/img/feed_thumbnail/{acct2.did}/{cid2}").status, 200
        )
        local.xrpc_post(
            "com.atproto.admin.updateSubjectStatus",
            {
                "subject": {"$type": "com.atproto.admin.defs#repoRef", "did": acct2.did},
                "takedown": {"applied": True, "ref": "t5-p05"},
            },
            basic_auth=local.get_admin_basic_auth(),
            expected_status=200,
        )
        self.assertEqual(
            local.http_request("GET", f"/img/feed_thumbnail/{acct2.did}/{cid2}").status,
            404,
        )

    def test_t5_ps_06_p1_1_self_issued_verification_rejected(self) -> None:
        """P1-1: Untrusted self-issued or peer-issued app.bsky.graph.verification never yields verifiedStatus='valid'."""
        local = self._local()
        alice = local.create_pds_account("t5verA")
        bob = local.create_pds_account("t5verB")

        local.xrpc_post(
            "com.atproto.repo.putRecord",
            {
                "repo": alice.did,
                "collection": "app.bsky.actor.profile",
                "rkey": "self",
                "record": {
                    "$type": "app.bsky.actor.profile",
                    "displayName": "Alice Real",
                },
            },
            token=alice.access_jwt,
            expected_status=200,
        )
        # Alice self-issues a verification record for herself.
        local.xrpc_post(
            "com.atproto.repo.createRecord",
            {
                "repo": alice.did,
                "collection": "app.bsky.graph.verification",
                "record": {
                    "$type": "app.bsky.graph.verification",
                    "subject": alice.did,
                    "handle": alice.handle,
                    "displayName": "Alice Real",
                    "createdAt": _utc_iso_now(),
                },
            },
            token=alice.access_jwt,
            expected_status=200,
        )
        # Untrusted peer Bob also issues a verification record for Alice.
        local.xrpc_post(
            "com.atproto.repo.createRecord",
            {
                "repo": bob.did,
                "collection": "app.bsky.graph.verification",
                "record": {
                    "$type": "app.bsky.graph.verification",
                    "subject": alice.did,
                    "handle": alice.handle,
                    "displayName": "Alice Real",
                    "createdAt": _utc_iso_now(),
                },
            },
            token=bob.access_jwt,
            expected_status=200,
        )

        prof = local.xrpc_get(
            "app.bsky.actor.getProfile",
            params={"actor": alice.did},
            expected_status=200,
        ).require_json()
        ver = prof.get("verification")
        if ver is not None:
            self.assertNotEqual(ver.get("verifiedStatus"), "valid")

    def test_t5_ps_07_p1_2_postgate_disable_rule_and_get_quotes_enforced(self) -> None:
        """P1-2: Postgate #disableRule renders non-author quotes as #viewDetached and hides them from getQuotes."""
        local = self._local()
        alice = local.create_pds_account("t5pgA")
        bob = local.create_pds_account("t5pgB")

        post = _create_post(local, alice.access_jwt, alice.did, "No quoting allowed!")
        post_rkey = post["uri"].rsplit("/", 1)[-1]
        local.xrpc_post(
            "com.atproto.repo.putRecord",
            {
                "repo": alice.did,
                "collection": "app.bsky.feed.postgate",
                "rkey": post_rkey,
                "record": {
                    "$type": "app.bsky.feed.postgate",
                    "post": post["uri"],
                    "embeddingRules": [{"$type": "app.bsky.feed.postgate#disableRule"}],
                    "detachedEmbeddingUris": [],
                    "createdAt": _utc_iso_now(),
                },
            },
            token=alice.access_jwt,
            expected_status=200,
        )

        quote = _create_post(
            local,
            bob.access_jwt,
            bob.did,
            "Quoting despite disableRule",
            embed={
                "$type": "app.bsky.embed.record",
                "record": {"uri": post["uri"], "cid": post["cid"]},
            },
        )
        got = local.xrpc_get(
            "app.bsky.feed.getPosts",
            params={"uris": [quote["uri"]]},
            expected_status=200,
        ).require_json()["posts"]
        self.assertEqual(len(got), 1)
        emb_rec = (got[0].get("embed") or {}).get("record") or {}
        self.assertEqual(emb_rec.get("$type"), "app.bsky.embed.record#viewDetached")
        self.assertIs(emb_rec.get("detached"), True)

        quotes_out = local.xrpc_get(
            "app.bsky.feed.getQuotes",
            params={"uri": post["uri"]},
            expected_status=200,
        ).require_json()["posts"]
        quote_uris = [p.get("uri") for p in quotes_out]
        self.assertNotIn(quote["uri"], quote_uris)

    def test_t5_ps_08_p1_3_author_to_author_quote_block_enforced_for_third_party(self) -> None:
        """P1-3: Author-to-author block renders quoted post as #viewBlocked for unrelated 3rd-party & anon viewers."""
        local = self._local()
        alice = local.create_pds_account("t5qbA")
        bob = local.create_pds_account("t5qbB")
        charlie = local.create_pds_account("t5qbC")

        post = _create_post(local, alice.access_jwt, alice.did, "Alice private quote target")
        quote = _create_post(
            local,
            bob.access_jwt,
            bob.did,
            "Bob quotes Alice",
            embed={
                "$type": "app.bsky.embed.record",
                "record": {"uri": post["uri"], "cid": post["cid"]},
            },
        )
        # Alice blocks Bob
        local.xrpc_post(
            "com.atproto.repo.createRecord",
            {
                "repo": alice.did,
                "collection": "app.bsky.graph.block",
                "record": {
                    "$type": "app.bsky.graph.block",
                    "subject": bob.did,
                    "createdAt": _utc_iso_now(),
                },
            },
            token=alice.access_jwt,
            expected_status=200,
        )

        # Unrelated Charlie and unauthenticated viewer BOTH see #viewBlocked, never Alice's text.
        for tok in (charlie.access_jwt, None):
            got = local.xrpc_get(
                "app.bsky.feed.getPosts",
                params={"uris": [quote["uri"]]},
                token=tok,
                expected_status=200,
            ).require_json()["posts"]
            self.assertEqual(len(got), 1)
            emb_rec = (got[0].get("embed") or {}).get("record") or {}
            self.assertEqual(emb_rec.get("$type"), "app.bsky.embed.record#viewBlocked")
            self.assertNotIn("Alice private quote target", str(got))

        quotes_charlie = local.xrpc_get(
            "app.bsky.feed.getQuotes",
            params={"uri": post["uri"]},
            token=charlie.access_jwt,
            expected_status=200,
        ).require_json()["posts"]
        self.assertNotIn(quote["uri"], [p.get("uri") for p in quotes_charlie])

    def test_t5_ps_09_p1_4_ozone_takedown_and_blocks_redacted_in_notifications_and_unread_count(
        self,
    ) -> None:
        """P1-4: Ozone !takedown and actor blocks suppress both listNotifications and getUnreadCount."""
        local = self._local()
        alice = local.create_pds_account("t5ntA")
        bob = local.create_pds_account("t5ntB")
        carol = local.create_pds_account("t5ntC")
        ozone_did = local.get_server_did_doc()["id"]
        mod_tok, mod_basic = local.get_ozone_mod_auth()

        root = _create_post(local, alice.access_jwt, alice.did, "Alice notification root")
        reply_ref = {
            "root": {"uri": root["uri"], "cid": root["cid"]},
            "parent": {"uri": root["uri"], "cid": root["cid"]},
        }
        bob_rep = _create_post(
            local, bob.access_jwt, bob.did, "Bob abusive reply", reply=reply_ref
        )
        carol_rep = _create_post(
            local, carol.access_jwt, carol.did, "Carol reply", reply=reply_ref
        )

        cnt0 = local.xrpc_get(
            "app.bsky.notification.getUnreadCount",
            token=alice.access_jwt,
            expected_status=200,
        ).require_json()["count"]
        self.assertEqual(cnt0, 2)

        # Ozone !takedown on Bob's reply -> disappears from listNotifications AND decrements getUnreadCount!
        local.xrpc_post(
            "tools.ozone.moderation.emitEvent",
            {
                "event": {
                    "$type": "tools.ozone.moderation.defs#modEventLabel",
                    "createLabelVals": ["!takedown"],
                    "negateLabelVals": [],
                },
                "subject": {
                    "$type": "com.atproto.repo.strongRef",
                    "uri": bob_rep["uri"],
                    "cid": bob_rep["cid"],
                },
                "createdBy": ozone_did,
            },
            token=mod_tok,
            basic_auth=mod_basic,
            expected_status=200,
        )
        notifs1 = local.xrpc_get(
            "app.bsky.notification.listNotifications",
            token=alice.access_jwt,
            headers={"atproto-accept-labelers": f"{ozone_did};redact"},
            expected_status=200,
        ).require_json()["notifications"]
        uris1 = [n.get("uri") for n in notifs1]
        self.assertNotIn(bob_rep["uri"], uris1)
        self.assertIn(carol_rep["uri"], uris1)
        cnt1 = local.xrpc_get(
            "app.bsky.notification.getUnreadCount",
            token=alice.access_jwt,
            headers={"atproto-accept-labelers": f"{ozone_did};redact"},
            expected_status=200,
        ).require_json()["count"]
        self.assertEqual(cnt1, 1)

        # Alice blocks Carol -> both listNotifications and getUnreadCount drop to 0!
        local.xrpc_post(
            "com.atproto.repo.createRecord",
            {
                "repo": alice.did,
                "collection": "app.bsky.graph.block",
                "record": {
                    "$type": "app.bsky.graph.block",
                    "subject": carol.did,
                    "createdAt": _utc_iso_now(),
                },
            },
            token=alice.access_jwt,
            expected_status=200,
        )
        notifs2 = local.xrpc_get(
            "app.bsky.notification.listNotifications",
            token=alice.access_jwt,
            headers={"atproto-accept-labelers": f"{ozone_did};redact"},
            expected_status=200,
        ).require_json()["notifications"]
        self.assertEqual(len(notifs2), 0)
        cnt2 = local.xrpc_get(
            "app.bsky.notification.getUnreadCount",
            token=alice.access_jwt,
            headers={"atproto-accept-labelers": f"{ozone_did};redact"},
            expected_status=200,
        ).require_json()["count"]
        self.assertEqual(cnt2, 0)

    def test_t5_ps_10_p1_5_tls_check_foreign_domain_and_root_host_squatting_blocked(self) -> None:
        """P1-5: /tls-check denies foreign domains even if signed up in dev mode; PDS root host squatting rejected 400."""
        probe = self._probe()
        self.assertIn(
            probe.http_request(
                "GET", "/tls-check", params={"domain": "victim-bank.example.com"}
            ).status,
            (400, 404),
        )
        self.assertIn(
            probe.http_request("GET", "/tls-check", params={"domain": "127.0.0.1"}).status,
            (400, 404),
        )

        local = self._local()
        # Bare PDS root hostname squatting is ALWAYS rejected 400.
        r_squat = local.xrpc_post(
            "com.atproto.server.createAccount",
            {
                "handle": "localhost",
                "email": "squat@e2e.invalid",
                "password": "Password123!",
            },
        )
        self.assertEqual(r_squat.status, 400)

        # Even if a foreign domain handle is attempted in dev mode, /tls-check MUST STILL reject it 404.
        foreign = f"victim-bank-{secrets.token_hex(4)}.example.com"
        _ = local.xrpc_post(
            "com.atproto.server.createAccount",
            {
                "handle": foreign,
                "email": "foreign@e2e.invalid",
                "password": "Password123!",
            },
        )
        r_tls_foreign = local.http_request("GET", "/tls-check", params={"domain": foreign})
        self.assertEqual(
            r_tls_foreign.status,
            404,
            f"/tls-check approved foreign domain {foreign!r} with HTTP {r_tls_foreign.status}",
        )

        # Legitimate hosted subdomain of availableUserDomains still passes /tls-check 200.
        legit = local.create_pds_account("t5tls")
        r_tls_ok = local.http_request("GET", "/tls-check", params={"domain": legit.handle})
        self.assertEqual(r_tls_ok.status, 200)

    def test_t5_ps_11_p1_6_x_forwarded_host_poisoning_blocked_on_well_known(self) -> None:
        """P1-6: Untrusted X-Forwarded-Host / Host headers cannot poison did.json, ozone-metadata.json, or oauth metadata."""
        probe = self._probe()
        evil_host = "evil.attacker.invalid"
        for path in (
            "/.well-known/did.json",
            "/.well-known/ozone-metadata.json",
            "/.well-known/oauth-protected-resource",
        ):
            r_xfh = probe.http_request(
                "GET",
                path,
                headers={
                    "X-Forwarded-Host": evil_host,
                    "X-Forwarded-Proto": "https",
                },
            )
            self.assertEqual(r_xfh.status, 200, f"Expected 200 on {path}, got {r_xfh.status}")
            self.assertNotIn(
                evil_host,
                r_xfh.text(),
                f"X-Forwarded-Host poisoned {path}: {r_xfh.text()[:200]}",
            )

            st_h, _, raw_h = _raw_http_request(
                probe.target_url,
                "GET",
                path,
                headers={"Host": evil_host},
            )
            self.assertEqual(st_h, 200, f"Expected 200 on {path} with forged Host")
            self.assertNotIn(
                evil_host,
                raw_h.decode("utf-8", errors="replace"),
                f"Forged Host header poisoned {path}",
            )

        # P2-NEW-1: Forged non-canonical port on trusted host MUST NOT be reflected in did.json.
        r_forged_port = self._local().http_request(
            "GET",
            "/.well-known/did.json",
            headers={"X-Forwarded-Host": "connect.ombhrum.com:9999"},
        )
        self.assertEqual(r_forged_port.status, 200)
        self.assertNotIn(
            ":9999",
            r_forged_port.text(),
            f"Forged non-canonical port reflected in did.json: {r_forged_port.text()[:200]}",
        )

    def test_t5_ps_12_p1_7_get_actor_likes_enforces_bidirectional_blocks(self) -> None:
        """P1-7: getActorLikes enforces bi-directional blocks (both blocker and blocked receive empty feed)."""
        local = self._local()
        alice = local.create_pds_account("t5lkA")
        bob = local.create_pds_account("t5lkB")
        carol = local.create_pds_account("t5lkC")

        post = _create_post(local, carol.access_jwt, carol.did, "Carol liked target")
        local.xrpc_post(
            "com.atproto.repo.createRecord",
            {
                "repo": alice.did,
                "collection": "app.bsky.feed.like",
                "record": {
                    "$type": "app.bsky.feed.like",
                    "subject": {"uri": post["uri"], "cid": post["cid"]},
                    "createdAt": _utc_iso_now(),
                },
            },
            token=alice.access_jwt,
            expected_status=200,
        )

        before = local.xrpc_get(
            "app.bsky.feed.getActorLikes",
            params={"actor": alice.did},
            token=bob.access_jwt,
            expected_status=200,
        ).require_json()["feed"]
        self.assertGreaterEqual(len(before), 1)

        # Direction 1: Alice blocks Bob -> Bob cannot inspect Alice's likes.
        blk_a = local.xrpc_post(
            "com.atproto.repo.createRecord",
            {
                "repo": alice.did,
                "collection": "app.bsky.graph.block",
                "record": {
                    "$type": "app.bsky.graph.block",
                    "subject": bob.did,
                    "createdAt": _utc_iso_now(),
                },
            },
            token=alice.access_jwt,
            expected_status=200,
        ).require_json()
        after_a = local.xrpc_get(
            "app.bsky.feed.getActorLikes",
            params={"actor": alice.did},
            token=bob.access_jwt,
            expected_status=200,
        ).require_json()["feed"]
        self.assertEqual(len(after_a), 0)

        # Direction 2: Delete Alice's block, then Bob blocks Alice -> Bob still sees empty feed.
        local.xrpc_post(
            "com.atproto.repo.deleteRecord",
            {
                "repo": alice.did,
                "collection": "app.bsky.graph.block",
                "rkey": blk_a["uri"].rsplit("/", 1)[-1],
            },
            token=alice.access_jwt,
            expected_status=200,
        )
        local.xrpc_post(
            "com.atproto.repo.createRecord",
            {
                "repo": bob.did,
                "collection": "app.bsky.graph.block",
                "record": {
                    "$type": "app.bsky.graph.block",
                    "subject": alice.did,
                    "createdAt": _utc_iso_now(),
                },
            },
            token=bob.access_jwt,
            expected_status=200,
        )
        after_b = local.xrpc_get(
            "app.bsky.feed.getActorLikes",
            params={"actor": alice.did},
            token=bob.access_jwt,
            expected_status=200,
        ).require_json()["feed"]
        self.assertEqual(len(after_b), 0)

    def test_t5_ps_13_p1_8_request_crawl_rate_limit_and_dns_ssrf_guard(self) -> None:
        """P1-8: Unauthenticated requestCrawl blocks malformed/SSRF hosts (400) and rate-limits host floods (429)."""
        probe = self._probe()
        r_bad = probe.xrpc_post(
            "com.atproto.sync.requestCrawl",
            {"hostname": "http://127.0.0.1:9999/bad"},
        )
        self.assertEqual(r_bad.status, 400)

        local = self._local()
        statuses: List[int] = []
        tag = secrets.token_hex(4)
        for idx in range(12):
            r = local.xrpc_post(
                "com.atproto.sync.requestCrawl",
                {"hostname": f"flood-{tag}-{idx}.invalid.example"},
            )
            statuses.append(r.status)
        self.assertIn(
            429,
            statuses,
            f"Expected 429 RateLimitExceeded during unauthenticated requestCrawl flood, got {statuses}",
        )

    def test_t5_ps_14_p2_1_p2_2_ozone_created_by_spoof_and_self_disable_blocked(self) -> None:
        """P2-1 + P2-2: Ozone blocks createdBy audit spoofing (403) and blocks admin self-disable/self-demote (400)."""
        local = self._local()
        alice = local.create_pds_account("t5ozA")
        bob = local.create_pds_account("t5ozB")
        carol = local.create_pds_account("t5ozC")
        mod_tok, mod_basic = local.get_ozone_mod_auth()
        ozone_did = local.get_server_did_doc()["id"]

        local.xrpc_post(
            "tools.ozone.team.addMember",
            {"did": bob.did, "role": "tools.ozone.team.defs#roleTriage"},
            token=mod_tok,
            basic_auth=mod_basic,
            expected_status=200,
        )
        local.xrpc_post(
            "tools.ozone.team.addMember",
            {"did": carol.did, "role": "tools.ozone.team.defs#roleAdmin"},
            token=mod_tok,
            basic_auth=mod_basic,
            expected_status=200,
        )

        # P2-1: Triage Bob attempting to attribute emitEvent to Alice MUST fail 403.
        r_spoof = local.xrpc_post(
            "tools.ozone.moderation.emitEvent",
            {
                "event": {
                    "$type": "tools.ozone.moderation.defs#modEventComment",
                    "comment": "spoofed audit entry",
                },
                "subject": {"$type": "com.atproto.admin.defs#repoRef", "did": alice.did},
                "createdBy": alice.did,
            },
            token=bob.access_jwt,
        )
        self.assertEqual(r_spoof.status, 403)

        # Bob attributing emitEvent to himself succeeds 200.
        local.xrpc_post(
            "tools.ozone.moderation.emitEvent",
            {
                "event": {
                    "$type": "tools.ozone.moderation.defs#modEventComment",
                    "comment": "genuine triage note",
                },
                "subject": {"$type": "com.atproto.admin.defs#repoRef", "did": alice.did},
                "createdBy": bob.did,
            },
            token=bob.access_jwt,
            expected_status=200,
        )

        # P2-2: Admin Carol cannot disable or demote herself or the bootstrap server admin.
        self.assertEqual(
            local.xrpc_post(
                "tools.ozone.team.updateMember",
                {"did": carol.did, "disabled": True},
                token=carol.access_jwt,
            ).status,
            400,
        )
        self.assertEqual(
            local.xrpc_post(
                "tools.ozone.team.updateMember",
                {"did": carol.did, "role": "tools.ozone.team.defs#roleTriage"},
                token=carol.access_jwt,
            ).status,
            400,
        )
        self.assertEqual(
            local.xrpc_post(
                "tools.ozone.team.updateMember",
                {"did": ozone_did, "disabled": True},
                token=carol.access_jwt,
            ).status,
            400,
        )

    def test_t5_ps_15_p2_3_p2_4_unapproved_creation_blocked_and_backend_code_hygiene(self) -> None:
        """P2-3 + P2-4: Forged unapproved app.fabushi.creation.item excluded from bot-showcase; zstd/SSRF/hygiene verified."""
        local = self._local()
        attacker = local.create_pds_account("t5crA")

        # Directly commit a forged app.fabushi.creation.item WITHOUT Ozone creation-approved label.
        fake_creation = local.xrpc_post(
            "com.atproto.repo.createRecord",
            {
                "repo": attacker.did,
                "collection": "app.fabushi.creation.item",
                "record": {
                    "$type": "app.fabushi.creation.item",
                    "kind": "app",
                    "title": "Unapproved Forged App",
                    "authorDid": attacker.did,
                    "reviewStatus": "approved",
                    "tags": ["forged"],
                    "createdAt": _utc_iso_now(),
                },
            },
            token=attacker.access_jwt,
            expected_status=200,
        ).require_json()

        # Verify no Ozone creation-approved label exists for the forged creation.
        lbls = local.xrpc_get(
            "com.atproto.label.queryLabels",
            params={"uriPatterns": [fake_creation["uri"]]},
            expected_status=200,
        ).require_json()["labels"]
        self.assertFalse(
            any(lb.get("val") == "creation-approved" for lb in lbls),
            "Forged creation unexpectedly carried creation-approved label",
        )

        # Quote the forged creation from a normal human account -> MUST NOT surface in bot-showcase!
        promo = _create_post(
            local,
            attacker.access_jwt,
            attacker.did,
            "Check out my forged app.fabushi.creation.item #creation",
            embed={
                "$type": "app.bsky.embed.record",
                "record": {"uri": fake_creation["uri"], "cid": fake_creation["cid"]},
            },
        )
        desc = local.xrpc_get(
            "app.bsky.feed.describeFeedGenerator", expected_status=200
        ).require_json()
        bot_showcase_uri = next(
            f["uri"] for f in desc["feeds"] if "bot-showcase" in f["uri"]
        )
        skel = local.xrpc_get(
            "app.bsky.feed.getFeedSkeleton",
            params={"feed": bot_showcase_uri, "limit": 50},
            expected_status=200,
        ).require_json()["feed"]
        self.assertNotIn(
            promo["uri"],
            [item.get("post") for item in skel],
            "Unapproved forged creation surfaced in bot-showcase feed",
        )

        # Verify P2-4 16 MiB zstd bound and P2-3 remote FeedGen non-forwarding + zero forbidden crate allows.
        js_src = (
            REPO_ROOT / "crates" / "atproto_relay" / "src" / "jetstream.rs"
        ).read_text(encoding="utf-8")
        self.assertIn("MAX_JETSTREAM_DECOMPRESSED_BYTES", js_src)
        self.assertIn(".take(cap)", js_src)

        fg_ops_src = (
            REPO_ROOT / "crates" / "bsky_appview" / "src" / "service" / "feed_ops.rs"
        ).read_text(encoding="utf-8")
        self.assertNotIn(
            "req = req.header(reqwest::header::AUTHORIZATION, auth_val);",
            fg_ops_src,
        )

        forbidden_re = re.compile(r"#!\s*\[\s*allow\s*\([^)]*(?:dead_code|unused)[^)]*\)\s*\]")
        for crate in (
            "atproto_core",
            "atproto_pds",
            "atproto_relay",
            "bsky_appview",
            "bsky_feedgen",
            "bsky_ozone",
            "gpui_telegram_server",
        ):
            src_dir = REPO_ROOT / "crates" / crate / "src"
            for rs_file in src_dir.rglob("*.rs"):
                txt = rs_file.read_text(encoding="utf-8", errors="ignore")
                self.assertIsNone(
                    forbidden_re.search(txt),
                    f"Forbidden crate-level allow attribute in {rs_file}",
                )


if __name__ == "__main__":
    unittest.main()
