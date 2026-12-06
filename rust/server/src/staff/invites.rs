use aws_lc_rs::{digest, hmac};
use axum::{
    Extension, Form,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::Response,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{NaiveDate, NaiveDateTime, Utc};
use minijinja::{Value, context};
use serde::{Deserialize, Serialize};
use sqlx::{MySqlConnection, Row};

use crate::{
    App,
    auth::access,
    auth::legacy_session::Actor,
    auth::login,
    auth::passwords,
    db::settings::{self, SettingValue, Settings},
    email::{self, Email},
    registration::form::{length, valid_email},
    render::legacy_html::{self, escape},
    staff::pairing::lock_round,
    staff::roster_notice as staff_roster_notice,
    unavailable,
};

const PATH: &str = "/staff/invite/";
const DONE: &str = "/public/staff-invite/complete/";
pub const INVITE_COUNT: &str = "start_tournament_staff_invites_sent";

pub const ROLES: &[(&str, &str, Option<&str>)] = &[
    ("full_tab_staff", "Full power tab staff", None),
    (
        "add_scratches",
        "Add scratches",
        Some("MIT-TAB: Add scratches"),
    ),
    (
        "manage_scratches",
        "Create and view scratches",
        Some("MIT-TAB: Create and view scratches"),
    ),
    (
        "checkin_helper",
        "Check-in helper",
        Some("MIT-TAB: Check-in helper"),
    ),
    (
        "data_entry_helper",
        "Data entry helper",
        Some("MIT-TAB: Data entry helper"),
    ),
    (
        "tab_assistant",
        "Tab assistant",
        Some("MIT-TAB: Tab assistant"),
    ),
];

#[derive(Serialize)]
struct PresetDetail {
    value: &'static str,
    label: &'static str,
    summary: &'static str,
    can: &'static [&'static str],
    cannot: &'static [&'static str],
}

const PRESET_DETAILS: &[PresetDetail] = &[
    PresetDetail {
        value: "full_tab_staff",
        label: "Full power tab staff",
        summary: "Unrestricted tab staff access.",
        can: &[
            "Access all tab staff pages and workflows.",
            "Invite staff and manage permission presets.",
            "Change settings, run pairings, manage scratches, and use admin tools.",
        ],
        cannot: &[],
    },
    PresetDetail {
        value: "add_scratches",
        label: "Add scratches",
        summary: "One-purpose scratch entry role.",
        can: &["Open the Add Scratch page and submit new scratches."],
        cannot: &[
            "View existing scratches.",
            "See whether a submitted scratch already exists.",
            "Access other tab staff pages.",
        ],
    },
    PresetDetail {
        value: "manage_scratches",
        label: "Create and view scratches",
        summary: "Scratch entry plus read-only scratch review.",
        can: &[
            "Add new scratches.",
            "View global, team, and judge scratch lists.",
        ],
        cannot: &[
            "Modify or delete existing scratches.",
            "Access data entry, check-in, settings, or pairing pages.",
        ],
    },
    PresetDetail {
        value: "checkin_helper",
        label: "Check-in helper",
        summary: "Check-in desk role.",
        can: &[
            "View the batch check-in page.",
            "Check in or undo check-ins for teams, judges, and rooms.",
        ],
        cannot: &[
            "Create or edit tournament data.",
            "View scratches, settings, pairings, or email management.",
        ],
    },
    PresetDetail {
        value: "data_entry_helper",
        label: "Data entry helper",
        summary: "Roster and room data maintenance role.",
        can: &[
            "View, create, edit, and delete debaters, teams, schools, judges, and rooms.",
            "Bulk import teams, judges, and rooms.",
        ],
        cannot: &[
            "View or modify scratches.",
            "Change check-ins, settings, pairings, rankings, backups, or email management.",
        ],
    },
    PresetDetail {
        value: "tab_assistant",
        label: "Tab assistant",
        summary: "Data entry plus check-in support.",
        can: &[
            "Do everything in Check-in helper.",
            "Do everything in Data entry helper.",
        ],
        cannot: &[
            "View or modify scratches.",
            "Change settings, pairings, rankings, backups, or email management.",
        ],
    },
];

#[derive(Deserialize)]
pub struct InviteForm {
    #[serde(default)]
    csrfmiddlewaretoken: String,
    pub email: String,
    pub username: String,
    #[serde(default)]
    pub permission_preset: String,
}

impl InviteForm {
    pub fn setup(email: &str, username: &str, preset: &str) -> Self {
        Self {
            csrfmiddlewaretoken: String::new(),
            email: email.into(),
            username: username.into(),
            permission_preset: preset.into(),
        }
    }
}

pub async fn page(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    headers: HeaderMap,
) -> Response {
    if !superuser(actor) {
        return access::access_denied();
    }
    render(&app, actor, &headers, None, None).await
}

fn superuser(actor: Actor) -> bool {
    matches!(
        actor,
        Actor::User {
            board: false,
            superuser: true,
            ..
        }
    )
}

fn invite_fields(form: Option<&InviteForm>) -> Vec<Value> {
    let email = form.map_or("", |f| f.email.as_str());
    let username = form.map_or("", |f| f.username.as_str());
    let choice = form
        .map(|f| f.permission_preset.as_str())
        .filter(|role| !role.is_empty())
        .unwrap_or("full_tab_staff");

    let email_value = if email.is_empty() {
        String::new()
    } else {
        format!(r#" value="{}""#, escape(email))
    };
    let email_field = context! {
        label_tag => Value::from_safe_string(r#"<label for="id_email">Email:</label>"#.into()),
        input => format!(r#"<input type="email" name="email"{email_value} maxlength="320" class="form-control" required id="id_email">"#),
        errors => Vec::<&str>::new(),
        checkbox => false,
    };

    let username_value = if username.is_empty() {
        String::new()
    } else {
        format!(r#" value="{}""#, escape(username))
    };
    let username_field = context! {
        label_tag => Value::from_safe_string(r#"<label for="id_username">Username:</label>"#.into()),
        input => format!(
            r#"<input type="text" name="username"{username_value} maxlength="150" class="form-control" aria-describedby="id_username_helptext" required id="id_username">"#
        ),
        help_text => "This is the username the invitee will use to sign in. For an existing staff account, enter that account's current username.",
        help_id => "id_username_helptext",
        errors => Vec::<&str>::new(),
        checkbox => false,
    };

    let mut select = String::from(
        r#"<select name="permission_preset" class="form-control" aria-describedby="id_permission_preset_helptext" id="id_permission_preset">"#,
    );
    for &(id, label, _) in ROLES {
        let selected = if choice == id { " selected" } else { "" };
        select.push_str(&format!(
            "\n  <option value=\"{id}\"{selected}>{label}</option>\n"
        ));
    }
    select.push_str("\n</select>");
    let preset_field = context! {
        label_tag => Value::from_safe_string(r#"<label for="id_permission_preset">Permission preset:</label>"#.into()),
        input => select,
        help_text => "Choose the narrowest role this staffer needs. Only full power tab staff can access the entire admin surface.",
        help_id => "id_permission_preset_helptext",
        errors => Vec::<&str>::new(),
        checkbox => false,
    };

    vec![email_field, username_field, preset_field]
}

async fn render(
    app: &App,
    actor: Actor,
    headers: &HeaderMap,
    error: Option<&str>,
    form: Option<&InviteForm>,
) -> Response {
    let result = async {
        let mut db = app.db.begin().await?;
        let shell = legacy_html::shell(&mut db, actor, PATH).await?;
        db.commit().await?;
        let Ok(csrf) = login::TemplateCsrf::new(headers) else {
            return Ok(unavailable());
        };
        let visible_fields = invite_fields(form);
        let non_field_errors = error.map(|msg| {
            Value::from_safe_string(format!(
                r#"<ul class="errorlist nonfield"><li>{}</li></ul>"#,
                escape(msg)
            ))
        });
        let mut response = staff_roster_notice::render(
            app,
            headers,
            PATH,
            "tab/invite_staff.html",
            shell,
            context! {
                title => "Invite Tab Staff",
                csrf_input => csrf.input(),
                form => context! { visible_fields, non_field_errors },
                staff_preset_details => PRESET_DETAILS,
            },
            if error.is_some() {
                StatusCode::UNPROCESSABLE_ENTITY
            } else {
                StatusCode::OK
            },
        );
        csrf.set_cookie(&mut response, headers);
        Ok::<_, sqlx::Error>(response)
    }
    .await;
    result.unwrap_or_else(|_| unavailable())
}

pub async fn submit(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    headers: HeaderMap,
    Form(form): Form<InviteForm>,
) -> Response {
    if !superuser(actor) {
        return access::access_denied();
    }
    if !login::valid_csrf(&headers, &form.csrfmiddlewaretoken) {
        return login::csrf_error();
    }
    match send(&app, &headers, actor, &form, false).await {
        Ok(_) => staff_roster_notice::saved(
            &app,
            &headers,
            PATH,
            &format!("Sent staff invite to {}.", form.email.trim()),
        ),
        Err(error) => render(&app, actor, &headers, Some(error), Some(&form)).await,
    }
}

pub async fn send(
    app: &App,
    headers: &HeaderMap,
    actor: Actor,
    input: &InviteForm,
    setup: bool,
) -> Result<i32, &'static str> {
    const DATABASE: &str = "Could not prepare the staff invite.";
    let Actor::User {
        id: inviter,
        board: false,
        superuser: true,
        ..
    } = actor
    else {
        return Err("Staff invitations require full tab staff access.");
    };
    let username = input.username.trim();
    let email = input.email.trim();
    if !valid_email(email)
        || !length(username, 150)
        || username.is_empty()
        || !username
            .chars()
            .all(|ch| ch.is_alphanumeric() || "@.+-_".contains(ch))
    {
        return Err("Enter a valid email address and username.");
    }
    let preset = if input.permission_preset.is_empty() {
        "full_tab_staff"
    } else {
        input.permission_preset.as_str()
    };
    let (_, _, group) = ROLES
        .iter()
        .find(|&&(key, _, _)| key == preset)
        .ok_or("Select a staff permission preset.")?;
    let origin = email::origin(headers).ok_or("The tournament URL could not be determined.")?;
    let mut tx = app.db.begin().await.map_err(|_| DATABASE)?;
    lock_round(&mut tx).await.map_err(|_| DATABASE)?;
    match access::refreshed_user(&mut tx, app, actor, headers).await {
        Ok(Actor::User {
            board: false,
            superuser: true,
            ..
        }) => {}
        Err(access::PortalAccessError::Database) => return Err(DATABASE),
        _ => return Err("Staff invitations require full tab staff access."),
    }
    let settings = Settings::load(
        &mut tx,
        &["start_tournament_wizard_completed", INVITE_COUNT],
    )
    .await
    .map_err(|_| DATABASE)?;
    let completed = ["1", "yes", "true", "on"].contains(
        &settings
            .string("start_tournament_wizard_completed", "1")
            .to_ascii_lowercase()
            .trim(),
    );
    if setup && completed {
        return Err("Tournament setup is already complete.");
    }

    let conflicting = sqlx::query(
        "SELECT u.id, u.username, u.email, u.is_staff, u.is_active, u.is_superuser,
                u.password, u.last_login,
                EXISTS(
                    SELECT 1 FROM auth_user_groups m JOIN auth_group g ON g.id = m.group_id
                    WHERE m.user_id = u.id AND g.name = 'APDA Board') AS is_board,
                EXISTS(SELECT 1 FROM auth_user_groups m WHERE m.user_id = u.id) AS has_groups,
                EXISTS(SELECT 1 FROM auth_user_user_permissions p WHERE p.user_id = u.id) AS has_perms,
                EXISTS(SELECT 1 FROM django_admin_log l WHERE l.user_id = u.id) AS has_admin_log
         FROM auth_user u WHERE u.email = ? OR u.username = ? ORDER BY u.id FOR UPDATE",
    )
    .bind(email)
    .bind(username)
    .fetch_all(&mut *tx)
    .await
    .map_err(|_| DATABASE)?;
    if conflicting.len() > 1 {
        return Err("The email or username already belongs to a different account.");
    }
    let (id, created_placeholder) = if let Some(row) = conflicting.first() {
        let id: i32 = row.try_get("id").map_err(|_| DATABASE)?;
        let staff: bool = row.try_get("is_staff").map_err(|_| DATABASE)?;
        let active: bool = row.try_get("is_active").map_err(|_| DATABASE)?;
        let superuser: bool = row.try_get("is_superuser").map_err(|_| DATABASE)?;
        let password: String = row.try_get("password").map_err(|_| DATABASE)?;
        let last_login: Option<NaiveDateTime> = row.try_get("last_login").map_err(|_| DATABASE)?;
        let board: bool = row.try_get("is_board").map_err(|_| DATABASE)?;
        let has_groups: bool = row.try_get("has_groups").map_err(|_| DATABASE)?;
        let has_perms: bool = row.try_get("has_perms").map_err(|_| DATABASE)?;
        let has_admin_log: bool = row.try_get("has_admin_log").map_err(|_| DATABASE)?;
        let previous_name: String = row.try_get("username").map_err(|_| DATABASE)?;
        let previous_email: String = row.try_get("email").map_err(|_| DATABASE)?;
        let stranded_placeholder = !active
            && !staff
            && !superuser
            && last_login.is_none()
            && password.starts_with('!')
            && !has_groups
            && !has_perms
            && !has_admin_log;
        if (!staff && !stranded_placeholder) || board {
            return Err("The existing account cannot be invited as tab staff.");
        }
        if id == inviter {
            return Err("Enter another staff member’s email and username.");
        }
        if previous_name != username || !previous_email.eq_ignore_ascii_case(email) {
            return Err("The email or username already belongs to a different account.");
        }
        (id, stranded_placeholder)
    } else {
        let unusable = format!("!{}", passwords::random_secret()?);
        let id = sqlx::query(
            "INSERT INTO auth_user (username, password, email, first_name, last_name, is_staff, is_superuser, is_active, date_joined)
             VALUES (?, ?, ?, '', '', FALSE, FALSE, FALSE, UTC_TIMESTAMP(6))",
        )
        .bind(username)
        .bind(unusable)
        .bind(email)
        .execute(&mut *tx)
        .await
        .map_err(|_| DATABASE)?
        .last_insert_id() as i32;
        (id, true)
    };
    let token = passwords::random_secret()?;
    let uid = URL_SAFE_NO_PAD.encode(id.to_string());
    let url = format!("{origin}/public/staff-invite/{uid}/{token}/");
    let text_body = format!(
        "Hello,\n\n\
         You have been invited to join the MIT-TAB staff site as a tournament administrator.\n\n\
         Username: {username}\n\n\
         Use the link below to set your password and finish creating your account:\n\
         {url}\n\n\
         If you were not expecting this invitation, you can safely ignore this email.\n\n\
         Thanks,\n\
         The Tab Team",
    );
    let message = Email::templated(
        email.into(),
        "Your invitation to join MIT-TAB".into(),
        text_body,
        "emails/staff_invite.html",
        "Set your password to finish creating your MIT-TAB staff account.",
        context! { username, invite_url => &url },
    )
    .map_err(|_| DATABASE)?;
    let Some(mailer) = email::service() else {
        tx.rollback().await.map_err(|_| DATABASE)?;
        if let Ok(mut db) = app.db.acquire().await {
            let _ = invite_log(
                &mut db,
                username,
                email,
                &message,
                Some("Email delivery is unavailable."),
            )
            .await;
        }
        return Err("Email delivery is unavailable.");
    };
    tx.commit().await.map_err(|_| DATABASE)?;
    match mailer.send(&message).await {
        Ok(()) => {
            let phase3: Result<i32, &'static str> = async {
                let mut apply_tx = app.db.begin().await.map_err(|_| DATABASE)?;
                lock_round(&mut apply_tx).await.map_err(|_| DATABASE)?;
                match access::refreshed_user(&mut apply_tx, app, actor, headers).await {
                    Ok(Actor::User {
                        board: false,
                        superuser: true,
                        ..
                    }) => {}
                    Err(access::PortalAccessError::Database) => return Err(DATABASE),
                    _ => return Err("Staff invitations require full tab staff access."),
                }
                let target = sqlx::query(
                    "SELECT u.username, u.email, u.password, u.last_login, u.is_staff, EXISTS(
                         SELECT 1 FROM auth_user_groups m JOIN auth_group g ON g.id = m.group_id
                         WHERE m.user_id = u.id AND g.name = 'APDA Board') AS is_board
                     FROM auth_user u WHERE u.id = ? FOR UPDATE",
                )
                .bind(id)
                .fetch_optional(&mut *apply_tx)
                .await
                .map_err(|_| DATABASE)?;
                let Some(row) = target else {
                    return Err(DATABASE);
                };
                let current_username: String = row.try_get("username").map_err(|_| DATABASE)?;
                let current_email: String = row.try_get("email").map_err(|_| DATABASE)?;
                let current_password: String = row.try_get("password").map_err(|_| DATABASE)?;
                let current_last_login: Option<NaiveDateTime> =
                    row.try_get("last_login").map_err(|_| DATABASE)?;
                let current_staff: bool = row.try_get("is_staff").map_err(|_| DATABASE)?;
                let current_board: bool = row.try_get("is_board").map_err(|_| DATABASE)?;
                if current_board
                    || (!created_placeholder && !current_staff)
                    || current_username != username
                    || !current_email.eq_ignore_ascii_case(email)
                {
                    return Err("The existing account cannot be invited as tab staff.");
                }
                sqlx::query(
                    "UPDATE auth_user SET is_active = TRUE, is_staff = TRUE, is_superuser = ? WHERE id = ?",
                )
                .bind(group.is_none())
                .bind(id)
                .execute(&mut *apply_tx)
                .await
                .map_err(|_| DATABASE)?;
                sqlx::query(
                    "DELETE m FROM auth_user_groups m JOIN auth_group g ON m.group_id = g.id WHERE m.user_id = ?
                     AND g.name IN ('MIT-TAB: Add scratches', 'MIT-TAB: Create and view scratches', 'MIT-TAB: Check-in helper',
                                    'MIT-TAB: Data entry helper', 'MIT-TAB: Tab assistant')",
                )
                .bind(id)
                .execute(&mut *apply_tx)
                .await
                .map_err(|_| DATABASE)?;
                if let Some(group) = group {
                    sqlx::query(
                        "INSERT INTO auth_group (name) VALUES (?) ON DUPLICATE KEY UPDATE name = name",
                    )
                    .bind(group)
                    .execute(&mut *apply_tx)
                    .await
                    .map_err(|_| DATABASE)?;
                    sqlx::query(
                        "INSERT INTO auth_user_groups (user_id, group_id) SELECT ?, id FROM auth_group WHERE name = ?",
                    )
                    .bind(id)
                    .bind(group)
                    .execute(&mut *apply_tx)
                    .await
                    .map_err(|_| DATABASE)?;
                }
                let hash = invite_token_hash(
                    &token,
                    &current_username,
                    &current_email,
                    &current_password,
                    current_last_login,
                );
                sqlx::query(
                    "INSERT INTO mittab_staff_invite_token (user_id, token_hash, expires_at)
                     VALUES (?, ?, UTC_TIMESTAMP(6) + INTERVAL 3 DAY)
                     ON DUPLICATE KEY UPDATE token_hash = ?, expires_at = UTC_TIMESTAMP(6) + INTERVAL 3 DAY",
                )
                .bind(id)
                .bind(hash.as_ref())
                .bind(hash.as_ref())
                .execute(&mut *apply_tx)
                .await
                .map_err(|_| DATABASE)?;
                invite_log(&mut apply_tx, username, email, &message, None)
                    .await
                    .map_err(|_| DATABASE)?;
                let count = if setup {
                    let current = Settings::load(&mut apply_tx, &[INVITE_COUNT])
                        .await
                        .map_err(|_| DATABASE)?
                        .integer(INVITE_COUNT, 0)
                        .saturating_add(1);
                    settings::put(&mut apply_tx, INVITE_COUNT, SettingValue::Number(current))
                        .await
                        .map_err(|_| DATABASE)?;
                    current
                } else {
                    settings.integer(INVITE_COUNT, 0)
                };
                apply_tx.commit().await.map_err(|_| DATABASE)?;
                Ok(count)
            }
            .await;
            match phase3 {
                Ok(count) => Ok(count),
                Err(error) => {
                    if let Ok(mut db) = app.db.acquire().await {
                        cleanup_placeholder(&mut db, id, created_placeholder).await;
                        let _ = invite_log(&mut db, username, email, &message, Some(error)).await;
                    }
                    Err(error)
                }
            }
        }
        Err(error) => {
            if let Ok(mut db) = app.db.acquire().await {
                cleanup_placeholder(&mut db, id, created_placeholder).await;
                let _ = invite_log(&mut db, username, email, &message, Some(error)).await;
            }
            Err(error)
        }
    }
}

async fn cleanup_placeholder(db: &mut MySqlConnection, id: i32, created_placeholder: bool) {
    if created_placeholder {
        let _ = sqlx::query(
            "DELETE FROM auth_user
             WHERE id = ? AND is_active = FALSE AND is_staff = FALSE AND is_superuser = FALSE
               AND last_login IS NULL AND password LIKE '!%'",
        )
        .bind(id)
        .execute(db)
        .await;
    }
}

async fn invite_log(
    db: &mut MySqlConnection,
    username: &str,
    address: &str,
    message: &Email,
    error: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO tab_staffinviteemaillog (email_payload, username, email, successful, error_message, sent_at)
         VALUES (?, ?, ?, ?, ?, UTC_TIMESTAMP(6))",
    )
    .bind(message.snapshot())
    .bind(username)
    .bind(address)
    .bind(error.is_none())
    .bind(error.unwrap_or_default())
    .execute(db)
    .await?;
    Ok(())
}

async fn valid_user(
    app: &App,
    db: &mut MySqlConnection,
    id: i32,
    token: &str,
    lock: bool,
) -> Result<Option<String>, sqlx::Error> {
    let query = if lock {
        "SELECT username, email, password, last_login FROM auth_user u
         WHERE id = ? AND u.is_active = TRUE AND u.is_staff = TRUE AND NOT EXISTS(
            SELECT 1 FROM auth_group g JOIN auth_user_groups m ON m.group_id = g.id
            WHERE m.user_id = u.id AND g.name = 'APDA Board') FOR UPDATE"
    } else {
        "SELECT username, email, password, last_login FROM auth_user u
         WHERE id = ? AND u.is_active = TRUE AND u.is_staff = TRUE AND NOT EXISTS(
            SELECT 1 FROM auth_group g JOIN auth_user_groups m ON m.group_id = g.id
            WHERE m.user_id = u.id AND g.name = 'APDA Board')"
    };
    let Some((username, email, password, last_login)) =
        sqlx::query_as::<_, (String, String, String, Option<NaiveDateTime>)>(query)
            .bind(id)
            .fetch_optional(&mut *db)
            .await?
    else {
        return Ok(None);
    };
    if login::valid_csrf_token(token) {
        let hash = invite_token_hash(token, &username, &email, &password, last_login);
        let found: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM mittab_staff_invite_token WHERE user_id = ? AND token_hash = ? AND expires_at > UTC_TIMESTAMP(6))",
        )
        .bind(id)
        .bind(hash.as_ref())
        .fetch_one(db)
        .await?;
        return Ok(found.then_some(username));
    }
    Ok(app
        .django_secret
        .as_ref()
        .filter(|secret| legacy_valid(secret.as_bytes(), id, token, &password, &email, last_login))
        .map(|_| username))
}

fn invite_token_hash(
    token: &str,
    username: &str,
    email: &str,
    password: &str,
    last_login: Option<NaiveDateTime>,
) -> digest::Digest {
    let login = last_login
        .map(|value| value.format("%Y-%m-%d %H:%M:%S%.6f").to_string())
        .unwrap_or_default();
    let mut ctx = digest::Context::new(&digest::SHA256);
    for field in [
        "mittab-staff-invite-v2",
        token,
        username,
        email,
        password,
        &login,
    ] {
        ctx.update(&(field.len() as u64).to_be_bytes());
        ctx.update(field.as_bytes());
    }
    ctx.finish()
}

fn legacy_valid(
    secret: &[u8],
    id: i32,
    token: &str,
    password: &str,
    email: &str,
    last_login: Option<NaiveDateTime>,
) -> bool {
    let Some((stamp, signature)) = token.split_once('-') else {
        return false;
    };
    let Ok(seconds) = i64::from_str_radix(stamp, 36) else {
        return false;
    };
    let epoch = NaiveDate::from_ymd_opt(2001, 1, 1)
        .unwrap()
        .and_hms_opt(0, 0, 0)
        .unwrap();
    let age = (Utc::now().naive_utc() - epoch)
        .num_seconds()
        .saturating_sub(seconds);
    if !(0..=259_200).contains(&age) || signature.len() != 32 {
        return false;
    }
    let login = last_login
        .map(|value| value.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_default();
    let mut salt = b"django.contrib.auth.tokens.PasswordResetTokenGenerator".to_vec();
    salt.extend_from_slice(secret);
    let key = digest::digest(&digest::SHA256, &salt);
    let key = hmac::Key::new(hmac::HMAC_SHA256, key.as_ref());
    let value = format!("{id}{password}{login}{seconds}{email}");
    let expected = hmac::sign(&key, value.as_bytes());
    let encoded = hex::encode(expected.as_ref());
    let compact: String = encoded.chars().step_by(2).collect();
    let comparison = hmac::Key::new(hmac::HMAC_SHA256, secret);
    hmac::verify(
        &comparison,
        compact.as_bytes(),
        hmac::sign(&comparison, signature.as_bytes()).as_ref(),
    )
    .is_ok()
}

fn user_id(uid: &str) -> Option<i32> {
    if uid.len() > 16 {
        return None;
    }
    let bytes = URL_SAFE_NO_PAD.decode(uid).ok()?;
    let id = std::str::from_utf8(&bytes).ok()?.parse::<i32>().ok()?;
    (id > 0).then_some(id)
}

pub async fn confirm(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    Path((uid, token)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let path = format!("/public/staff-invite/{uid}/{token}/");
    let Some(id) = user_id(&uid) else {
        return confirmation(&app, actor, &headers, &path, false, None).await;
    };
    let valid = {
        let Ok(mut db) = app.db.acquire().await else {
            return unavailable();
        };
        match valid_user(&app, &mut db, id, &token, false).await {
            Ok(user) => user.is_some(),
            Err(_) => return unavailable(),
        }
    };
    confirmation(&app, actor, &headers, &path, valid, None).await
}

#[derive(Deserialize)]
pub struct PasswordForm {
    csrfmiddlewaretoken: String,
    new_password1: String,
    new_password2: String,
}

pub async fn accept(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    Path((uid, token)): Path<(String, String)>,
    headers: HeaderMap,
    Form(form): Form<PasswordForm>,
) -> Response {
    if !login::valid_csrf(&headers, &form.csrfmiddlewaretoken) {
        return login::csrf_error();
    }
    let path = format!("/public/staff-invite/{uid}/{token}/");
    let Some(id) = user_id(&uid) else {
        return confirmation(&app, actor, &headers, &path, false, None).await;
    };
    let Ok(mut tx) = app.db.begin().await else {
        return unavailable();
    };
    let username = match valid_user(&app, &mut tx, id, &token, true).await {
        Ok(Some(name)) => name,
        Ok(None) => {
            drop(tx);
            return confirmation(&app, actor, &headers, &path, false, None).await;
        }
        Err(_) => return unavailable(),
    };
    let password = form.new_password1;
    let valid = password == form.new_password2
        && (8..=256).contains(&password.chars().count())
        && !password.chars().all(char::is_numeric)
        && !password.eq_ignore_ascii_case(&username)
        && !matches!(
            password.to_ascii_lowercase().as_str(),
            "password" | "password1" | "12345678" | "letmein123" | "qwerty123"
        );
    if !valid {
        drop(tx);
        return confirmation(
            &app,
            actor,
            &headers,
            &path,
            true,
            Some(
                "Enter matching passwords with at least 8 characters. Choose a password different from your username.",
            ),
        )
        .await;
    }
    let Ok(Ok(encoded)) =
        tokio::task::spawn_blocking(move || passwords::encode(password.as_bytes())).await
    else {
        return unavailable();
    };
    let result = async {
        sqlx::query("UPDATE auth_user SET password = ? WHERE id = ?")
            .bind(encoded)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM mittab_staff_invite_token WHERE user_id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await
    }
    .await;
    if result.is_err() {
        return unavailable();
    }
    access::found(DONE)
}

fn password_fields(error: Option<&str>) -> Vec<Value> {
    let field1 = context! {
        label_tag => Value::from_safe_string(r#"<label for="id_new_password1">New password:</label>"#.into()),
        input => r#"<input type="password" name="new_password1" autocomplete="new-password" class="form-control" required id="id_new_password1">"#,
        errors => Vec::<&str>::new(),
        checkbox => false,
    };
    let attrs2 = if error.is_some() {
        r#"class="form-control is-invalid" aria-invalid="true" aria-describedby="id_new_password2_error""#
    } else {
        r#"class="form-control""#
    };
    let field2 = context! {
        label_tag => Value::from_safe_string(r#"<label for="id_new_password2">New password confirmation:</label>"#.into()),
        input => format!(r#"<input type="password" name="new_password2" autocomplete="new-password" {attrs2} required id="id_new_password2">"#),
        errors => error.into_iter().collect::<Vec<_>>(),
        error_id => error.map(|_| "id_new_password2_error"),
        checkbox => false,
    };
    vec![field1, field2]
}

async fn confirmation(
    app: &App,
    actor: Actor,
    headers: &HeaderMap,
    path: &str,
    validlink: bool,
    error: Option<&str>,
) -> Response {
    let result = async {
        let mut db = app.db.begin().await?;
        let shell = legacy_html::shell(&mut db, actor, path).await?;
        db.commit().await?;
        let Ok(csrf) = login::TemplateCsrf::new(headers) else {
            return Ok(unavailable());
        };
        let visible_fields = password_fields(error);
        let mut response = legacy_html::render(
            "registration/staff_invite_confirm.html",
            shell,
            context! {
                csrf_input => csrf.input(),
                validlink,
                form => context! { visible_fields },
            },
            if error.is_some() {
                StatusCode::UNPROCESSABLE_ENTITY
            } else {
                StatusCode::OK
            },
        );
        csrf.set_cookie(&mut response, headers);
        Ok::<_, sqlx::Error>(response)
    }
    .await;
    result.unwrap_or_else(|_| unavailable())
}

pub async fn complete(State(app): State<App>, Extension(actor): Extension<Actor>) -> Response {
    let result = async {
        let mut db = app.db.begin().await?;
        let shell = legacy_html::shell(&mut db, actor, DONE).await?;
        db.commit().await?;
        Ok::<_, sqlx::Error>(legacy_html::render(
            "registration/staff_invite_complete.html",
            shell,
            context! {},
            StatusCode::OK,
        ))
    }
    .await;
    result.unwrap_or_else(|_| unavailable())
}
