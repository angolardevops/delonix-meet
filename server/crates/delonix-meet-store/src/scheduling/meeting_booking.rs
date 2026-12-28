//! Gravar uma reunião acabada de marcar.

use delonix_meet_domain::scheduling::meeting_booking::NewMeeting;
use sqlx::PgConnection;
use uuid::Uuid;

/// A reunião, os convidados e os endereços externos, **na transacção de quem
/// chama**: o registo do webhook tem de entrar na mesma. Devolve o id.
pub async fn insert(conn: &mut PgConnection, new: &NewMeeting) -> Result<Uuid, sqlx::Error> {
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO meetings (owner_id, title, description, kind, starts_at, duration_min, room_ref,
                               recurrence_freq, recurrence_interval, recurrence_until, recurrence_count, recurrence_byday,
                               format, waiting_room, auto_record, record_quality, sms_reminder_min, org_id,
                               room_code)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19)
         RETURNING id",
    )
    .bind(new.host)
    .bind(&new.title)
    .bind(&new.description)
    .bind(&new.kind)
    .bind(new.starts_at)
    .bind(new.duration_min)
    .bind(new.room_ref)
    .bind(&new.recurrence.freq)
    .bind(new.recurrence.interval)
    .bind(new.recurrence.until)
    .bind(new.recurrence.count)
    .bind(&new.recurrence.byday)
    .bind(&new.options.format)
    .bind(new.options.waiting_room)
    .bind(new.options.auto_record)
    .bind(&new.options.record_quality)
    .bind(new.sms_reminder_min)
    .bind(new.org_id)
    .bind(&new.room_code)
    .fetch_one(&mut *conn)
    .await?;
    sqlx::query(
        "INSERT INTO meeting_invitees (meeting_id, user_id)
         SELECT $1, u FROM unnest($2::uuid[]) u ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(&new.invitees)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "INSERT INTO meeting_external_invitees (meeting_id, email, invited_by)
         SELECT $1, e, $3 FROM unnest($2::text[]) e ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(&new.external_emails)
    .bind(new.host)
    .execute(&mut *conn)
    .await?;
    Ok(id)
}
