//! ログイン、②の登録、端末の承認のテスト。HTTP の要求から、両方のデータベースで確かめる
//! （走らせ方は `tests/store/main.rs` を参照）

mod accounts;
mod browsers;
mod client;
mod events;
mod login_methods;
mod web;
#[path = "../store/support.rs"]
#[macro_use]
#[allow(dead_code)]
mod support;

use std::collections::BTreeMap;

use axum::http::{Method, StatusCode};
use flequit_infrastructure_automerge::signatures::{KeyEntry, KeyRole, ReceiveKey, SecretKey};
use flequit_model::types::project_types::MemberRole;
use flequit_server::config::Registration;
use flequit_sync::api::{
    ConversionKey, ModeChange, ModeChangeStep, Preparation, SpaceKeys, WireItem, WireKeyWrap,
};
use flequit_sync::{
    AccessList, AccessListDraft, ContentMode, KeyRing, LinkProof, ReceiveSecret, SpaceId,
};
use sea_orm::{ConnectionTrait, Database};
use serde_json::json;

use accounts::{
    a_phone_goes_back_with_a_button, an_email_address_changes_alone,
    deleting_an_account_leaves_nothing_behind, projects_of_others_outlive_an_account,
};
use browsers::{
    a_browser_is_approved_from_a_device, a_browser_is_approved_with_the_recovery_key,
    a_browser_reaches_nothing_but_its_own_api, a_known_passkey_approves_a_browser,
    browsers_end_with_the_key_of_the_server, somebody_starts_without_the_app,
    starting_takes_more_than_a_password, the_page_is_handed_out_with_its_policy,
};
use client::{Device, PASSWORD, REDIRECT, SERVER, Server, code_from, to_values};
use events::{
    a_change_reaches_devices_on_another_server, a_connection_ends_with_its_login_or_approval,
    a_stopping_server_lets_go, changes_reach_everyone_who_reads_them, people_hear_of_requests,
};
use login_methods::{
    a_login_that_does_not_fit_is_refused, a_passkey_is_only_good_where_it_was_asked_for,
    a_passkey_logs_in, a_server_can_do_without_passwords, operators_see_and_sign_out_accounts,
    people_register_and_log_in_with_a_provider, providers_follow_the_registration_setting,
    ways_to_log_in_come_and_go,
};
use support::{DOC, Person, TestDatabase, Writer, shared_space};

on_both_databases!(
    items_travel_between_devices,
    an_unapproved_device_reaches_no_space,
    a_guest_joins_and_leaves,
    a_browser_api_needs_an_approved_login,
    the_browser_api_is_there_only_when_asked_for,
    the_page_is_handed_out_with_its_policy,
    a_browser_is_approved_from_a_device,
    a_browser_is_approved_with_the_recovery_key,
    a_browser_reaches_nothing_but_its_own_api,
    a_known_passkey_approves_a_browser,
    starting_takes_more_than_a_password,
    somebody_starts_without_the_app,
    browsers_end_with_the_key_of_the_server,
    a_sealed_server_hands_out_keys_it_cannot_open,
    two_devices_register_as_the_same_user,
    a_lone_device_comes_back_with_the_recovery_key,
    an_unapproved_device_reaches_only_its_own_things,
    a_request_can_be_turned_down,
    linking_takes_a_key_of_the_user,
    a_proof_works_once_for_one_session_and_one_server,
    an_account_and_a_user_belong_together,
    a_revoked_device_cannot_let_itself_back_in,
    refresh_tokens_are_used_once,
    a_code_is_used_once_and_only_with_its_verifier,
    signing_out_works_at_once,
    logging_in_again_replaces_the_session,
    expired_sessions_and_codes_do_not_work,
    guessing_passwords_is_slowed_down,
    invitations_create_one_account_each,
    a_closed_server_takes_no_accounts,
    a_password_reset_signs_every_device_out,
    pages_refuse_what_the_app_did_not_send,
    the_server_introduces_itself,
    changes_reach_everyone_who_reads_them,
    people_hear_of_requests,
    a_connection_ends_with_its_login_or_approval,
    a_change_reaches_devices_on_another_server,
    a_stopping_server_lets_go,
    people_register_and_log_in_with_a_provider,
    a_login_that_does_not_fit_is_refused,
    providers_follow_the_registration_setting,
    ways_to_log_in_come_and_go,
    a_passkey_logs_in,
    a_passkey_is_only_good_where_it_was_asked_for,
    a_server_can_do_without_passwords,
    operators_see_and_sign_out_accounts,
    a_phone_goes_back_with_a_button,
    an_email_address_changes_alone,
    deleting_an_account_leaves_nothing_behind,
    projects_of_others_outlive_an_account,
);

use web::{a_browser_api_needs_an_approved_login, the_browser_api_is_there_only_when_asked_for};

const EMAIL: &str = "ann@example.com";

async fn open_server(database: &TestDatabase) -> Server {
    Server::new(database.store().await, Registration::Open).await
}

/// 登録し、②を結び付けた最初の端末
async fn first_device(server: &Server, person: &Person) -> Device {
    let mut device = Device::new(server, "desktop");
    device.register(EMAIL).await;
    let linked = device
        .link(&person.device, person.principal, &person.entries)
        .await
        .data();
    assert_eq!(linked["is_approved"], true);
    device
}

/// 同じアカウントにログインし、まだ承認されていない 2 台目
async fn second_device(server: &Server, person: &Person) -> (Device, SecretKey) {
    let mut device = Device::new(server, "laptop");
    device.log_in(EMAIL, PASSWORD).await;
    let key = SecretKey::generate();
    let linked = device.link(&key, person.principal, &[]).await.data();
    assert_eq!(linked["is_approved"], false);
    (device, key)
}

async fn close(server: Server) {
    server.store.close().await.unwrap();
}

async fn two_devices_register_as_the_same_user(database: &TestDatabase) {
    let server = open_server(database).await;
    let person = Person::new();
    let first = first_device(&server, &person).await;

    // 2 台目は、だれとして参加するかをサーバから知る
    let mut second = Device::new(&server, "laptop");
    second.log_in(EMAIL, PASSWORD).await;
    let me = second.get("/v1/users/me").await.data();
    assert_eq!(me["user_id"], person.principal.user.to_string());
    assert_eq!(me["root"], person.principal.root.to_hex());
    let key = SecretKey::generate();
    second.link(&key, person.principal, &[]).await.data();
    for _ in 0..2 {
        second.ask_for_approval(person.principal, &key).await.data();
    }
    // 受け取り鍵は、その端末の鍵で署名したものだけを受け付ける
    let forged = second.ask_for_approval(person.principal, &person.device);
    assert_eq!(forged.await.error(), (400, "GENERAL_002".into()));
    assert!(!second.is_approved().await);

    // 1 台目が依頼を見て、公開鍵に署名する
    let requests = first.get("/v1/device-requests").await.data();
    let requests = requests["requests"].as_array().unwrap().clone();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["device_name"], "laptop");
    assert_eq!(
        requests[0]["public_key"],
        hex::encode(key.public_key().as_bytes())
    );
    let receive_key = KeyEntry::from_json(&requests[0]["receive_key"].to_string()).unwrap();
    assert!(receive_key.verify(&key.public_key()));
    let approval = KeyEntry::add(
        person.principal.user,
        KeyRole::Device,
        key.public_key(),
        &person.device,
    );
    // 受け取り鍵だけを先に載せることはできない
    let early = first.add_keys(std::slice::from_ref(&receive_key)).await;
    assert_eq!(early.error(), (400, "GENERAL_002".into()));
    let approved = [approval, receive_key];
    let added = first.add_keys(&approved).await.data();
    assert_eq!(added["added"], 2);

    // ログインし直さずに承認が効き、依頼は片付く
    assert!(second.is_approved().await);
    let requests = first.get("/v1/device-requests").await.data();
    assert_eq!(requests["requests"], json!([]));
    let mut expected = person.entries.clone();
    expected.extend(approved);
    assert_eq!(
        second.get("/v1/users/me/keys").await.data()["keys"],
        json!(to_values(&expected))
    );
    let sessions = second.get("/v1/auth/sessions").await.data();
    let mut names: Vec<_> = sessions["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|session| {
            (
                session["device_name"].as_str().unwrap(),
                session["is_current"].as_bool().unwrap(),
            )
        })
        .collect();
    names.sort_unstable();
    assert_eq!(names, [("desktop", false), ("laptop", true)]);
    close(server).await;
}

async fn a_lone_device_comes_back_with_the_recovery_key(database: &TestDatabase) {
    let server = open_server(database).await;
    let person = Person::new();
    first_device(&server, &person).await;
    let (second, key) = second_device(&server, &person).await;

    let approval = KeyEntry::add(
        person.principal.user,
        KeyRole::Device,
        key.public_key(),
        &person.recovery,
    );
    second.add_keys(&[approval]).await.data();

    assert!(second.is_approved().await);
    close(server).await;
}

async fn an_unapproved_device_reaches_only_its_own_things(database: &TestDatabase) {
    let server = open_server(database).await;
    let person = Person::new();
    first_device(&server, &person).await;
    let (second, key) = second_device(&server, &person).await;
    let (third, other_key) = {
        let mut device = Device::new(&server, "phone");
        device.log_in(EMAIL, PASSWORD).await;
        let key = SecretKey::generate();
        device.link(&key, person.principal, &[]).await.data();
        (device, key)
    };
    for (device, key) in [(&second, &key), (&third, &other_key)] {
        device.ask_for_approval(person.principal, key).await.data();
    }

    let seen = second.get("/v1/device-requests").await.data();
    let seen = seen["requests"].as_array().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0]["device_name"], "laptop");
    let others = third.get("/v1/device-requests").await.data();
    let other = others["requests"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(
        second
            .delete(&format!("/v1/device-requests/{other}"))
            .await
            .error(),
        (403, "AUTH_004".into())
    );
    // 自分の鍵で自分を承認することはできない
    let own = KeyEntry::add(
        person.principal.user,
        KeyRole::Device,
        key.public_key(),
        &key,
    );
    assert_eq!(
        second.add_keys(&[own]).await.error(),
        (400, "GENERAL_002".into())
    );
    assert!(!second.is_approved().await);
    // 自分の依頼は取り下げられる
    let own = seen[0]["id"].as_str().unwrap();
    second
        .delete(&format!("/v1/device-requests/{own}"))
        .await
        .data();
    close(server).await;
}

async fn a_request_can_be_turned_down(database: &TestDatabase) {
    let server = open_server(database).await;
    let person = Person::new();
    let first = first_device(&server, &person).await;
    let (second, key) = second_device(&server, &person).await;
    second.ask_for_approval(person.principal, &key).await.data();
    let requests = first.get("/v1/device-requests").await.data();
    let id = requests["requests"][0]["id"].as_str().unwrap().to_string();
    let path = format!("/v1/device-requests/{id}");

    first.delete(&path).await.data();

    let requests = second.get("/v1/device-requests").await.data();
    assert_eq!(requests["requests"], json!([]));
    assert_eq!(
        first.delete(&path).await.error(),
        (404, "GENERAL_003".into())
    );
    close(server).await;
}

async fn linking_takes_a_key_of_the_user(database: &TestDatabase) {
    let server = open_server(database).await;
    let person = Person::new();
    let mut thief = Device::new(&server, "thief");
    thief.register("thief@example.com").await;

    // 鍵の一覧はだれでも見られるが、その鍵を持っていなければ先に結び付けることはできない
    let own = SecretKey::generate();
    assert_eq!(
        thief
            .link(&own, person.principal, &person.entries)
            .await
            .error(),
        (403, "AUTH_004".into())
    );
    // 復旧鍵は端末の鍵にならない
    assert_eq!(
        thief
            .link(&person.recovery, person.principal, &person.entries)
            .await
            .error(),
        (403, "AUTH_004".into())
    );
    // 本人の鍵を名乗って、自分の鍵で署名する
    let nonce = thief.nonce().await;
    let mut forged = LinkProof::sign(&own, SERVER, &nonce, person.principal);
    forged.public_key = person.device.public_key();
    assert_eq!(
        thief
            .send_proof(&nonce, &forged, &person.entries)
            .await
            .error(),
        (400, "GENERAL_002".into())
    );
    assert_eq!(
        thief.get("/v1/users/me").await.data(),
        json!({ "user_id": null, "root": null, "is_approved": false, "email": "thief@example.com" })
    );
    assert_eq!(
        thief.ask_for_approval(person.principal, &own).await.error(),
        (403, "GENERAL_004".into())
    );
    // 本人の登録は妨げられない
    first_device(&server, &person).await;
    close(server).await;
}

async fn a_proof_works_once_for_one_session_and_one_server(database: &TestDatabase) {
    let server = open_server(database).await;
    let person = Person::new();
    let mut device = Device::new(&server, "desktop");
    device.register(EMAIL).await;
    let mut other = Device::new(&server, "other");
    other.register("bob@example.com").await;
    let refused = (400, "GENERAL_002".to_string());

    let nonce = device.nonce().await;
    let elsewhere = LinkProof::sign(
        &person.device,
        "https://evil.example",
        &nonce,
        person.principal,
    );
    let proof = LinkProof::sign(&person.device, SERVER, &nonce, person.principal);
    let send = async |device: &Device, proof: &LinkProof| {
        device.send_proof(&nonce, proof, &person.entries).await
    };
    assert_eq!(send(&device, &elsewhere).await.error(), refused);
    assert_eq!(send(&other, &proof).await.error(), refused);
    send(&device, &proof).await.data();
    assert_eq!(send(&device, &proof).await.error(), refused);
    close(server).await;
}

async fn an_account_and_a_user_belong_together(database: &TestDatabase) {
    let server = open_server(database).await;
    let person = Person::new();
    let first = first_device(&server, &person).await;
    let taken = (409, "AUTH_005".to_string());

    // アカウントに別の②は結び付けられない
    let another = Person::new();
    assert_eq!(
        first
            .link(&another.device, another.principal, &another.entries)
            .await
            .error(),
        taken
    );
    // 同じ②を別のアカウントにも結び付けられない
    let mut second_account = Device::new(&server, "desktop");
    second_account.register("ann2@example.com").await;
    assert_eq!(
        second_account
            .link(&person.device, person.principal, &person.entries)
            .await
            .error(),
        taken
    );
    // 同じ `UserId` でも起点が違えば別の人で、本人の結び付きに影響しない
    let impostor = Person::with_user(person.principal.user);
    second_account
        .link(&impostor.device, impostor.principal, &impostor.entries)
        .await
        .data();
    assert!(first.is_approved().await);
    assert_eq!(
        first.get("/v1/users/me/keys").await.data()["keys"],
        json!(to_values(&person.entries))
    );
    close(server).await;
}

/// 端末とパスワードの両方を盗まれても、失効させた後は戻れない
async fn a_revoked_device_cannot_let_itself_back_in(database: &TestDatabase) {
    let server = open_server(database).await;
    let person = Person::new();
    let user = person.principal.user;
    let first = first_device(&server, &person).await;
    let (stolen, stolen_key) = second_device(&server, &person).await;
    let approval = KeyEntry::add(
        user,
        KeyRole::Device,
        stolen_key.public_key(),
        &person.device,
    );
    first.add_keys(&[approval]).await.data();
    assert!(stolen.is_approved().await);

    let revocation = KeyEntry::revoke(user, stolen_key.key_id(), BTreeMap::new(), &person.device);
    first.add_keys(&[revocation]).await.data();
    assert!(!stolen.is_approved().await);

    let refused = (400, "GENERAL_002".to_string());
    let fresh = SecretKey::generate();
    let approve_fresh = KeyEntry::add(user, KeyRole::Device, fresh.public_key(), &stolen_key);
    let revoke_owner = KeyEntry::revoke(user, person.device.key_id(), BTreeMap::new(), &stolen_key);
    for entry in [&approve_fresh, &revoke_owner] {
        assert_eq!(
            stolen.add_keys(std::slice::from_ref(entry)).await.error(),
            refused
        );
        assert_eq!(
            stolen
                .link(&fresh, person.principal, std::slice::from_ref(entry))
                .await
                .error(),
            refused
        );
    }
    assert_eq!(
        stolen
            .link(&stolen_key, person.principal, &[])
            .await
            .error(),
        refused
    );
    assert!(first.is_approved().await);
    close(server).await;
}

async fn refresh_tokens_are_used_once(database: &TestDatabase) {
    let server = open_server(database).await;
    let mut device = Device::new(&server, "desktop");
    device.register(EMAIL).await;
    let first = device.refresh.clone();
    let answer = device.refresh_with(&first).await;
    device.keep(&answer.data());
    assert_ne!(device.refresh, first);
    device.get("/v1/users/me").await.data();

    // 盗んだ人が古いものを使うと、盗まれた側も含めてセッションが終わる
    assert_eq!(
        device.refresh_with(&first).await.error(),
        (401, "AUTH_003".into())
    );
    let ended = (401, "AUTH_001".to_string());
    assert_eq!(device.refresh_with(&device.refresh).await.error(), ended);
    assert_eq!(device.get("/v1/users/me").await.error(), ended);
    assert_eq!(device.refresh_with("unknown").await.error(), ended);
    close(server).await;
}

async fn a_code_is_used_once_and_only_with_its_verifier(database: &TestDatabase) {
    let server = open_server(database).await;
    let mut device = Device::new(&server, "desktop");
    device.register(EMAIL).await;
    let input = [("email", EMAIL), ("password", PASSWORD)];
    let refused = (401, "AUTH_001".to_string());

    // 横取りした別のアプリは、検証値を知らない
    let code = code_from(&device.submit("/v1/auth/authorize", &input).await);
    let eavesdropper = Device::new(&server, "eavesdropper");
    assert_eq!(eavesdropper.try_redeem(&code).await.error(), refused);
    assert_eq!(device.try_redeem(&code).await.error(), refused);

    // 同時に使っても、通るのは 1 つだけ
    let code = code_from(&device.submit("/v1/auth/authorize", &input).await);
    let (left, right) = tokio::join!(device.try_redeem(&code), device.try_redeem(&code));
    let mut statuses = [left.status, right.status];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::UNAUTHORIZED]);
    close(server).await;
}

async fn signing_out_works_at_once(database: &TestDatabase) {
    let server = open_server(database).await;
    let person = Person::new();
    let first = first_device(&server, &person).await;
    let (second, _) = second_device(&server, &person).await;
    let ended = (401, "AUTH_001".to_string());

    // ほかの人の端末には届かない
    let mut stranger = Device::new(&server, "stranger");
    stranger.register("bob@example.com").await;
    let sessions = first.get("/v1/auth/sessions").await.data();
    let laptop = sessions["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|session| session["device_name"] == "laptop")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let path = format!("/v1/auth/sessions/{laptop}");
    assert_eq!(
        stranger.delete(&path).await.error(),
        (404, "GENERAL_003".into())
    );
    second.get("/v1/users/me").await.data();

    first.delete(&path).await.data();
    assert_eq!(second.get("/v1/users/me").await.error(), ended);
    assert_eq!(second.refresh_with(&second.refresh).await.error(), ended);

    let body = json!({ "refresh_token": first.refresh });
    let revoke = async || {
        server
            .call(Method::POST, "/v1/auth/revoke", None, Some(body.clone()))
            .await
            .data()
    };
    revoke().await;
    revoke().await;
    assert_eq!(first.get("/v1/users/me").await.error(), ended);
    close(server).await;
}

async fn logging_in_again_replaces_the_session(database: &TestDatabase) {
    let server = open_server(database).await;
    let person = Person::new();
    let mut device = first_device(&server, &person).await;
    let old = device.access.clone();

    // メールアドレスの大文字と小文字、前後の空白は区別しない
    device.log_in(" Ann@Example.com ", PASSWORD).await;

    let answer = server
        .call(Method::GET, "/v1/users/me", Some(&old), None)
        .await;
    assert_eq!(answer.error(), (401, "AUTH_001".into()));
    // 端末鍵を持っていることは、もう一度確かめる
    assert!(!device.is_approved().await);
    device
        .link(&person.device, person.principal, &[])
        .await
        .data();
    assert!(device.is_approved().await);
    let sessions = device.get("/v1/auth/sessions").await.data();
    assert_eq!(sessions["sessions"].as_array().unwrap().len(), 1);
    close(server).await;
}

async fn expired_sessions_and_codes_do_not_work(database: &TestDatabase) {
    let server = open_server(database).await;
    let mut device = Device::new(&server, "desktop");
    device.register(EMAIL).await;
    let input = [("email", EMAIL), ("password", PASSWORD)];
    let code = code_from(&device.submit("/v1/auth/authorize", &input).await);
    let db = Database::connect(&database.url).await.unwrap();
    for table in ["sessions", "one_time_tokens"] {
        db.execute_unprepared(&format!("UPDATE {table} SET expires_at = 1"))
            .await
            .unwrap();
    }
    db.close().await.unwrap();
    let expired = (401, "AUTH_001".to_string());

    // 片付ける前も後も使えない
    for _ in 0..2 {
        assert_eq!(device.get("/v1/users/me").await.error(), expired);
        assert_eq!(device.refresh_with(&device.refresh).await.error(), expired);
        assert_eq!(device.try_redeem(&code).await.error(), expired);
        server.store.purge_expired().await.unwrap();
    }
    device.log_in(EMAIL, PASSWORD).await;
    server.store.purge_expired().await.unwrap();
    device.get("/v1/users/me").await.data();
    close(server).await;
}

async fn guessing_passwords_is_slowed_down(database: &TestDatabase) {
    let server = open_server(database).await;
    let mut device = Device::new(&server, "desktop");
    device.register(EMAIL).await;
    let attempt = async |email: &str, password: &str| {
        device
            .submit(
                "/v1/auth/authorize",
                &[("email", email), ("password", password)],
            )
            .await
            .status
    };
    // 途中で正しく入れれば、数え直しになる
    for _ in 0..4 {
        assert_eq!(attempt(EMAIL, "wrong").await, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(attempt(EMAIL, PASSWORD).await, StatusCode::SEE_OTHER);

    // 登録の無いアドレスも同じに見える
    for email in [EMAIL, "nobody@example.com"] {
        for _ in 0..5 {
            assert_eq!(attempt(email, "wrong").await, StatusCode::UNAUTHORIZED);
        }
        assert_eq!(
            attempt(email, PASSWORD).await,
            StatusCode::TOO_MANY_REQUESTS
        );
    }
    // ログイン済みの端末と、ほかの人には響かない
    device.get("/v1/users/me").await.data();
    device.register("bob@example.com").await;
    close(server).await;
}

async fn invitations_create_one_account_each(database: &TestDatabase) {
    let server = Server::new(database.store().await, Registration::Invite).await;
    let invite = server.store.create_invite().await.unwrap();
    let device = Device::new(&server, "desktop");
    let register = async |email: &str, password: &str, invite: &str| {
        device
            .submit(
                "/v1/auth/register",
                &[("email", email), ("password", password), ("invite", invite)],
            )
            .await
            .status
    };
    assert_eq!(
        register(EMAIL, PASSWORD, "").await,
        StatusCode::UNAUTHORIZED
    );
    // 入力を直してやり直しても、招待は残っている
    assert_eq!(
        register(EMAIL, "short", &invite).await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        register("no address", PASSWORD, &invite).await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        register(EMAIL, PASSWORD, &invite).await,
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        register("bob@example.com", PASSWORD, &invite).await,
        StatusCode::UNAUTHORIZED
    );
    // 登録済みのアドレスで失敗したときも、招待は減らない
    let invite = server.store.create_invite().await.unwrap();
    assert_eq!(
        register("ANN@example.com", PASSWORD, &invite).await,
        StatusCode::CONFLICT
    );
    assert_eq!(
        register("bob@example.com", PASSWORD, &invite).await,
        StatusCode::SEE_OTHER
    );
    close(server).await;
}

async fn a_closed_server_takes_no_accounts(database: &TestDatabase) {
    let server = Server::new(database.store().await, Registration::Closed).await;
    let device = Device::new(&server, "desktop");
    let invite = server.store.create_invite().await.unwrap();
    let answer = device
        .submit(
            "/v1/auth/register",
            &[
                ("email", EMAIL),
                ("password", PASSWORD),
                ("invite", &invite),
            ],
        )
        .await;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST);
    assert!(server.store.login_account(EMAIL).await.unwrap().is_none());
    close(server).await;
}

async fn a_password_reset_signs_every_device_out(database: &TestDatabase) {
    const NEW_PASSWORD: &str = "another password";
    let server = open_server(database).await;
    let mut device = Device::new(&server, "desktop");
    device.register(EMAIL).await;
    let token = server.store.create_password_reset(EMAIL).await.unwrap();
    let page = server
        .get_page("/v1/auth/reset-password", &[("token", &token)])
        .await;
    assert!(page.text.contains(&token));
    let reset = async |password: &str| {
        server
            .submit(
                "/v1/auth/reset-password",
                "https://sync.example",
                &[("token", &token), ("password", password)],
            )
            .await
            .status
    };

    assert_eq!(reset("short").await, StatusCode::BAD_REQUEST);
    assert_eq!(reset(NEW_PASSWORD).await, StatusCode::OK);
    assert_eq!(reset("a third password").await, StatusCode::UNAUTHORIZED);

    assert_eq!(
        device.get("/v1/users/me").await.error(),
        (401, "AUTH_001".into())
    );
    let old = device
        .submit(
            "/v1/auth/authorize",
            &[("email", EMAIL), ("password", PASSWORD)],
        )
        .await;
    assert_eq!(old.status, StatusCode::UNAUTHORIZED);
    device.log_in(EMAIL, NEW_PASSWORD).await;
    close(server).await;
}

async fn pages_refuse_what_the_app_did_not_send(database: &TestDatabase) {
    let server = open_server(database).await;
    let device = Device::new(&server, "<b>desktop</b>");
    let good = device.authorization();
    fn borrow<'a>(fields: &'a [(&'static str, String)]) -> Vec<(&'a str, &'a str)> {
        fields
            .iter()
            .map(|(name, value)| (*name, &**value))
            .collect()
    }
    let page = server.get_page("/v1/auth/authorize", &borrow(&good)).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(!page.text.contains("<b>"), "{}", page.text);

    // 別のサイトへは、正しいパスワードでもコードを渡さない
    let mut elsewhere = good.clone();
    elsewhere[0].1 = "https://evil.example/callback".into();
    let mut fields = borrow(&elsewhere);
    fields.extend([("email", EMAIL), ("password", PASSWORD)]);
    let register = "/v1/auth/register";
    let answer = server
        .submit(register, "https://sync.example", &fields)
        .await;
    assert_eq!(
        (answer.status, answer.location),
        (StatusCode::BAD_REQUEST, None)
    );

    // 別のサイトから送られたフォーム
    let mut fields = borrow(&good);
    fields.extend([("email", EMAIL), ("password", PASSWORD)]);
    for origin in ["https://evil.example", "null"] {
        let answer = server.submit(register, origin, &fields).await;
        assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{origin}");
    }
    let answer = server
        .submit(register, "https://sync.example", &fields)
        .await;
    assert!(answer.location.unwrap().as_str().starts_with(REDIRECT));
    close(server).await;
}

async fn the_server_introduces_itself(database: &TestDatabase) {
    let server = Server::new(database.store().await, Registration::Invite).await;
    let get = async |path: &str| server.call(Method::GET, path, None, None).await;
    assert_eq!(
        get("/v1/server").await.data(),
        json!({ "sync_format": 1, "content": "readable", "registration": "invite" })
    );
    assert_eq!(
        get("/v1/auth/methods").await.data(),
        json!({ "password": true, "passkey": true, "providers": [] })
    );
    // 失敗はどれも同じ形
    assert_eq!(
        get("/v1/nothing").await.error(),
        (404, "GENERAL_003".into())
    );
    assert_eq!(get("/v1/users/me").await.error(), (401, "AUTH_001".into()));
    let answer = server
        .call(Method::POST, "/v1/auth/token", None, Some(json!({})))
        .await;
    assert_eq!(answer.error(), (422, "GENERAL_002".into()));
    close(server).await;
}

/// 承認まで済んだ 2 台目
async fn approved_device(server: &Server, first: &Device, person: &Person) -> Device {
    let (second, key) = second_device(server, person).await;
    let approval = KeyEntry::add(
        person.principal.user,
        KeyRole::Device,
        key.public_key(),
        &person.device,
    );
    first.add_keys(&[approval]).await.data();
    second
}

async fn items_travel_between_devices(database: &TestDatabase) {
    let server = open_server(database).await;
    let person = Person::new();
    let first = first_device(&server, &person).await;
    let second = approved_device(&server, &first, &person).await;

    let space = first
        .post(
            "/v1/spaces",
            json!({ "doc": DOC.to_hex(), "kind": "project", "mode": "readable" }),
        )
        .await
        .data()["space_id"]
        .as_str()
        .unwrap()
        .to_string();
    // 一覧を届けるまで、置き場は自分にも見えない
    let status = first.post("/v1/sync/status", json!({})).await.data();
    assert_eq!(status["spaces"], json!([]));
    let access = person.access(SpaceId(space.parse().unwrap()), None, &person, Vec::new());
    let list: serde_json::Value = serde_json::from_str(&access.to_json()).unwrap();
    let access_path = format!("/v1/spaces/{space}/access");
    first
        .post(&access_path, json!({ "list": list }))
        .await
        .data();
    let elsewhere = format!("/v1/spaces/{}/access", uuid::Uuid::new_v4());
    let refused = first.post(&elsewhere, json!({ "list": list })).await;
    assert_eq!(refused.error(), (400, "GENERAL_002".into()));

    let mut writer = Writer::new(&person.device);
    let items: Vec<_> = ["one", "two", "three"]
        .map(|title| WireItem::new(&writer.write(title)))
        .into();
    let items_path = format!("/v1/spaces/{space}/items");
    let pushed = first
        .post(&items_path, json!({ "items": [items[0], items[2]] }))
        .await
        .data();
    assert_eq!(
        pushed["results"],
        json!([{ "stored": 1 }, { "rejected": "out_of_order" }])
    );
    let pushed = first
        .post(&items_path, json!({ "items": items }))
        .await
        .data();
    assert_eq!(
        pushed["results"],
        json!([{ "stored": 1 }, { "stored": 2 }, { "stored": 3 }])
    );
    let malformed = first
        .post(
            &items_path,
            json!({ "items": [{ "record": {}, "mode": "readable", "body": "" }] }),
        )
        .await;
    assert_eq!(malformed.error(), (400, "GENERAL_002".into()));

    let status = second.post("/v1/sync/status", json!({})).await.data();
    assert_eq!(status["store_id"], server.store.id().to_string());
    assert_eq!(
        status["spaces"],
        json!([{
            "space_id": space,
            "doc": DOC.to_hex(),
            "kind": "project",
            "mode": "readable",
            "role": "owner",
            "last_seq": 3,
            "access_seq": 0,
            "record_seqs": { (person.device.key_id().to_hex()): 2 },
            "member_requests": 0,
            "are_keys_due": false,
        }])
    );
    let page = second.get(&format!("{items_path}?after=1")).await.data();
    assert_eq!(page["has_more"], false);
    let seqs: Vec<_> = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["seq"].as_u64().unwrap())
        .collect();
    assert_eq!(seqs, [2, 3]);
    assert_eq!(page["items"][0]["record"], items[1].record);
    assert_eq!(page["items"][0]["body"], items[1].body);
    let lists = second.get(&access_path).await.data();
    assert_eq!(lists["lists"], json!([list]));

    second.delete(&format!("/v1/spaces/{space}")).await.data();
    let gone = first.get(&items_path).await;
    assert_eq!(gone.error(), (404, "GENERAL_003".into()));
    close(server).await;
}

async fn an_unapproved_device_reaches_no_space(database: &TestDatabase) {
    let server = open_server(database).await;
    let person = Person::new();
    let first = first_device(&server, &person).await;
    let (space, access) = shared_space(&server.store, &person, Vec::new()).await;
    let (second, _) = second_device(&server, &person).await;
    let path = format!("/v1/spaces/{}", space.0);
    let list: serde_json::Value = serde_json::from_str(&access.to_json()).unwrap();
    let calendar = json!({ "name": "Work", "query": "", "timezone": "Asia/Tokyo" });
    for answer in [
        second.get("/v1/calendar-feeds").await,
        second.post("/v1/calendar-feeds", calendar).await,
        second.post("/v1/sync/status", json!({})).await,
        second
            .post(
                "/v1/spaces",
                json!({ "doc": DOC.to_hex(), "kind": "project", "mode": "readable" }),
            )
            .await,
        second.get(&format!("{path}/items")).await,
        second
            .post(&format!("{path}/items"), json!({ "items": [] }))
            .await,
        second.get(&format!("{path}/access")).await,
        second
            .post(&format!("{path}/access"), json!({ "list": list }))
            .await,
        second.delete(&path).await,
        second
            .post(&format!("{path}/leave"), json!({ "items": [] }))
            .await,
        second
            .post(
                &format!("{path}/member-requests"),
                json!({ "display_name": "" }),
            )
            .await,
        second.get(&format!("{path}/member-requests")).await,
    ] {
        assert_eq!(answer.error(), (403, "AUTH_004".into()));
    }
    first.get(&format!("{path}/items")).await.data();
    close(server).await;
}

async fn a_guest_joins_and_leaves(database: &TestDatabase) {
    let server = open_server(database).await;
    let owner = Person::new();
    let first = first_device(&server, &owner).await;
    let (space, access) = shared_space(&server.store, &owner, Vec::new()).await;
    let path = format!("/v1/spaces/{}", space.0);

    let guest = Person::new();
    let mut theirs = Device::new(&server, "phone");
    theirs.register("bob@example.com").await;
    theirs
        .link(&guest.device, guest.principal, &guest.entries)
        .await
        .data();
    let keys_of = |person: &Person| {
        format!(
            "/v1/users/{}/{}/keys",
            person.principal.user,
            person.principal.root.to_hex()
        )
    };
    let hidden = theirs.get(&keys_of(&owner)).await;
    assert_eq!(hidden.error(), (404, "GENERAL_003".into()));

    let requests = format!("{path}/member-requests");
    theirs
        .post(&requests, json!({ "display_name": "Bob" }))
        .await
        .data();
    let keys = theirs.get(&keys_of(&owner)).await.data();
    assert_eq!(keys["keys"], json!(to_values(&owner.entries)));
    let seen = first.get(&requests).await.data()["requests"].clone();
    assert_eq!(seen.as_array().unwrap().len(), 1);
    assert_eq!(seen[0]["user_id"], guest.principal.user.to_string());
    assert_eq!(seen[0]["root"], guest.principal.root.to_hex());
    assert_eq!(seen[0]["display_name"], "Bob");

    let request = format!(
        "{requests}/{}/{}",
        guest.principal.user,
        guest.principal.root.to_hex()
    );
    first.delete(&request).await.data();
    let gone = first.delete(&request).await;
    assert_eq!(gone.error(), (404, "GENERAL_003".into()));

    let members = vec![guest.as_member(MemberRole::Editor)];
    let list = owner.access(space, Some(&access), &owner, members);
    server
        .store
        .put_access(&owner.principal, &list, None)
        .await
        .unwrap();
    let item = WireItem::new(&Writer::new(&guest.device).write("I am leaving"));
    let nothing = theirs
        .post(&format!("{path}/leave"), json!({ "items": [] }))
        .await;
    assert_eq!(nothing.error(), (400, "GENERAL_002".into()));
    theirs
        .post(&format!("{path}/leave"), json!({ "items": [item] }))
        .await
        .data();
    let gone = theirs.get(&format!("{path}/items")).await;
    assert_eq!(gone.error(), (404, "GENERAL_003".into()));
    let items = first.get(&format!("{path}/items")).await.data()["items"].clone();
    assert_eq!(items.as_array().unwrap().len(), 1);

    // サーバに登録していない人の鍵も、代わりに届けられる。偽の一覧は受け取らない
    let absent = Person::new();
    let keys = json!({ "keys": to_values(&absent.entries) });
    let added = first.post(&keys_of(&absent), keys.clone()).await.data();
    assert_eq!(added["added"], 2);
    let forged = first.post(&keys_of(&Person::new()), keys).await;
    assert_eq!(forged.error(), (400, "GENERAL_002".into()));
    close(server).await;
}

async fn a_sealed_server_hands_out_keys_it_cannot_open(database: &TestDatabase) {
    let store = database.store().await;
    let server = Server::with_content(store, Registration::Open, ContentMode::Sealed).await;
    let info = server.call(Method::GET, "/v1/server", None, None).await;
    assert_eq!(info.data()["content"], "sealed");
    let mut person = Person::new();
    let secret = ReceiveSecret::generate();
    person.entries.push(KeyEntry::receive(
        person.principal.user,
        secret.public_key(),
        &person.device,
    ));
    let device = first_device(&server, &person).await;
    let create = async |mode: &str| {
        let request = json!({ "doc": DOC.to_hex(), "kind": "project", "mode": mode });
        device.post("/v1/spaces", request).await
    };
    // 登録したときと違う方式の置き場は作らない
    assert_eq!(
        create("readable").await.error(),
        (409, "SYNC_005".to_string())
    );
    let id = create("sealed").await.data()["space_id"].clone();
    let space = SpaceId(id.as_str().unwrap().parse().unwrap());
    let path = format!("/v1/spaces/{}", space.0);

    let ring = KeyRing::create(space);
    let wraps = vec![WireKeyWrap::new(
        &ring.wrap_for(&secret.public_key()).unwrap(),
    )];
    let draft = AccessListDraft {
        space,
        doc: DOC,
        owner: person.principal,
        members: Vec::new(),
        content: ContentMode::Sealed,
        key_epoch: Some(ring.epoch()),
    };
    let list = AccessList::sign(&person.device, None, draft).unwrap();
    let list: serde_json::Value = serde_json::from_str(&list.to_json()).unwrap();
    device
        .post(
            &format!("{path}/access"),
            json!({ "list": list, "keys": { "wraps": wraps } }),
        )
        .await
        .data();

    let keys_path = format!("{path}/key-wraps");
    let kept: SpaceKeys = serde_json::from_value(device.get(&keys_path).await.data()).unwrap();
    assert_eq!((kept.epoch, kept.previous.len()), (1, 0));
    let kept: Vec<_> = kept
        .wraps
        .iter()
        .map(|wrap| wrap.parse().unwrap())
        .collect();
    let opened = KeyRing::open(space, &ring.epoch(), &kept, &[], &secret).unwrap();
    let item = ring.seal(Writer::new(&person.device).write("a secret title"));
    let pushed = device
        .post(
            &format!("{path}/items"),
            json!({ "items": [WireItem::new(&item)] }),
        )
        .await
        .data();
    assert_eq!(pushed["results"], json!([{ "stored": 1 }]));
    let received = device.get(&format!("{path}/items")).await.data();
    let received: WireItem = serde_json::from_value(received["items"][0].clone()).unwrap();
    opened
        .unseal(received.parse().unwrap())
        .unwrap()
        .check_readable()
        .unwrap();
    let again = json!({ "epoch": 1, "wraps": wraps });
    device.post(&keys_path, again).await.data();
    let old = json!({ "epoch": 2, "wraps": wraps });
    assert_eq!(
        device.post(&keys_path, old).await.error(),
        (409, "SYNC_006".into())
    );

    // 読める方式に変えるための準備を、所有者にだけ頼む
    server
        .store
        .set_content_target(ContentMode::Readable)
        .await
        .unwrap();
    let status = device.post("/v1/sync/status", json!({})).await.data();
    assert_eq!(status["content"], "sealed");
    assert_eq!(status["target"], "readable");
    assert_eq!(status["spaces"][0]["change"], "prepare");
    let change_path = format!("{path}/mode-change");
    let change: ModeChange = serde_json::from_value(device.get(&change_path).await.data()).unwrap();
    assert_eq!(change.target, ContentMode::Readable);
    assert!(change.prepared.is_none());
    let current = AccessList::from_json(&list.to_string()).unwrap();
    let mut draft = current.access.clone();
    draft.content = ContentMode::Readable;
    draft.key_epoch = None;
    let next = AccessList::sign(&person.device, Some(&current), draft).unwrap();
    let server_key = ReceiveKey::from_hex(&change.server_key).unwrap();
    let wrong = KeyRing::create(space);
    let prepare = |ring: &KeyRing| {
        serde_json::to_value(ModeChangeStep::Prepare(Preparation {
            list: serde_json::from_str(&next.to_json()).unwrap(),
            keys: None,
            key: ConversionKey::new(&ring.epoch(), &ring.wrap_for(&server_key).unwrap()),
        }))
        .unwrap()
    };
    let refused = device.post(&change_path, prepare(&wrong)).await;
    assert_eq!(refused.status.as_u16() / 100, 4, "not the key of the space");
    device.post(&change_path, prepare(&ring)).await.data();
    let status = device.post("/v1/sync/status", json!({})).await.data();
    assert!(status["spaces"][0]["change"].is_null());

    let eve = Person::new();
    let mut stranger = Device::new(&server, "phone");
    stranger.register("eve@example.com").await;
    stranger
        .link(&eve.device, eve.principal, &eve.entries)
        .await
        .data();
    let hidden = stranger.get(&change_path).await;
    assert_eq!(hidden.error(), (404, "GENERAL_003".into()));
    let hidden = stranger.post(&change_path, prepare(&ring)).await;
    assert_eq!(hidden.error(), (404, "GENERAL_003".into()));
    close(server).await;
}
