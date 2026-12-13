use super::*;

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn cancelling_a_restored_schedule_preserves_only_committed_work() {
    enum Cancel {
        Live,
        Restart,
        Restored,
        Keep,
    }
    for (committed, cancel) in [
        (false, Cancel::Restored),
        (true, Cancel::Restored),
        (false, Cancel::Keep),
        (false, Cancel::Live),
        (true, Cancel::Live),
        (false, Cancel::Restart),
        (true, Cancel::Restart),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        let host = Host::start(&profile).await;
        let install = host
            .admin(
                Method::POST,
                "/api/catalog/install",
                Some(json!({"entry":"ledger","id":"ledger"})),
            )
            .await;
        assert_eq!(install.status(), StatusCode::OK);
        let jobs = rusqlite::Connection::open(profile.join("jobs.sqlite")).unwrap();
        let app = rusqlite::Connection::open(profile.join("apps/ledger.sqlite3")).unwrap();
        jobs.execute_batch(
            "CREATE TRIGGER interrupt BEFORE UPDATE OF state ON scheduled_jobs
             WHEN OLD.state='dispatched' BEGIN SELECT RAISE(ABORT,'storage unavailable'); END;",
        )
        .unwrap();
        if !committed {
            app.execute_batch(
                "CREATE TRIGGER reject_write BEFORE INSERT ON notes
                 BEGIN SELECT RAISE(ABORT,'write unavailable'); END;",
            )
            .unwrap();
        }
        let schedules = "/api/apps/ledger/schedules";
        let rule = value(
            host.admin(
                Method::POST,
                schedules,
                Some(json!({
                    "tool":"record","input":{"message":"before restore"},"every_seconds":3600,
                    "due_at":runtap::jobs::now_millis()
                })),
            )
            .await,
            StatusCode::CREATED,
        )
        .await;
        let schedule = format!("{schedules}/{}", rule["id"].as_str().unwrap());
        wait_workflow(&host, "/api/activity", |rows| {
            rows.as_array()
                .unwrap()
                .iter()
                .any(|r| r["tool"] == "record")
        })
        .await;
        if matches!(cancel, Cancel::Live | Cancel::Restart) {
            let response = host.admin(Method::DELETE, &schedule, None).await;
            assert_eq!(response.status(), StatusCode::NO_CONTENT);
        }
        drop(host.daemon);
        let id: String = jobs
            .query_row(
                "SELECT id FROM scheduled_jobs WHERE state='dispatched' AND effect='local'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let count = app
            .query_row(
                "SELECT count(*) FROM __runtap_job_receipts WHERE job=?1",
                [&id],
                |r| r.get::<_, i64>(0),
            )
            .unwrap();
        assert_eq!(count, i64::from(committed));
        jobs.execute_batch("DROP TRIGGER interrupt").unwrap();
        app.execute_batch("DROP TRIGGER IF EXISTS reject_write")
            .unwrap();
        let path = format!("/api/apps/ledger/jobs/{id}");
        let held = if matches!(cancel, Cancel::Restart) {
            None
        } else {
            let hold = profile.join("restore-hold");
            std::fs::write(&hold, b"").unwrap();
            let review = Host::start(&profile).await;
            if matches!(cancel, Cancel::Restored) {
                let response = review.admin(Method::DELETE, &schedule, None).await;
                assert_eq!(response.status(), StatusCode::NO_CONTENT);
            }
            let held = value(review.admin(Method::GET, &path, None).await, StatusCode::OK).await;
            drop(review.daemon);
            std::fs::remove_file(hold).unwrap();
            Some(held)
        };
        let resumed = Host::start(&profile).await;
        let result = wait_workflow(&resumed, &path, |job| {
            matches!(
                job["job"]["state"].as_str(),
                Some("cancelled" | "completed")
            )
        })
        .await;
        let listed = resumed
            .admin(Method::POST, "/api/apps/ledger/tools/list", Some(json!({})))
            .await;
        let notes = value(listed, StatusCode::OK).await;
        if !matches!(cancel, Cancel::Keep) && !committed {
            assert_eq!(notes, json!({"notes":[]}));
            assert_eq!(result["job"]["state"], "cancelled");
            if let Some(held) = held {
                assert_eq!(held["job"]["state"], "cancelled");
            }
        } else {
            assert_eq!(
                notes,
                json!({"notes":[{"id":1,"message":"before restore"}]})
            );
            assert_eq!(result["result"], json!({"id":1,"saved":"before restore"}));
            let Some(held) = held else { continue };
            if committed {
                assert_eq!(held["result"], result["result"]);
                assert_eq!(held["job"]["state"], "completed");
            } else {
                assert_eq!(held["job"]["state"], "pending");
                assert!(held["job"]["dispatched_at"].is_null());
            }
        }
    }
}
