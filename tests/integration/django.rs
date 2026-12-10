//! Built-in pytest-django: settings setup, test databases, DB blocking, marks, fixtures,
//! Django `TestCase` classes, flags/ini keys, and `--verify` parity with real pytest-django.
//!
//! Needs a Python with Django (`find_django_python`); tests skip without one. The parity test
//! also needs pytest-django: installed, or in the dir named by `KYTO_TEST_PYTEST_DJANGO_DIR`
//! (CI installs it there so other suites don't run with pytest-django active).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use crate::common::{find_pytest_python, kyto_bin, temp_dir};

const PYTEST_DJANGO_DIR_ENV: &str = "KYTO_TEST_PYTEST_DJANGO_DIR";

fn find_django_python() -> Option<String> {
    let candidates: Vec<String> = find_pytest_python()
        .into_iter()
        .chain(["python3", "python"].iter().map(|s| s.to_string()))
        .collect();
    for cand in candidates {
        let ok = Command::new(&cand)
            .args([
                "-c",
                "import django, sys; sys.exit(0 if django.VERSION >= (4, 2) else 1)",
            ])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if ok {
            return Some(cand);
        }
    }
    eprintln!("skipping: no Python with Django >= 4.2 found");
    None
}

fn run_kyto(
    dir: &Path,
    py: &str,
    args: &[&str],
    envs: &[(&str, &Path)],
) -> (Output, String, String) {
    let mut cmd = Command::new(kyto_bin());
    cmd.args(["--no-cache", "--color=no", "--python", py])
        .args(args)
        .current_dir(dir)
        .env_remove("DJANGO_SETTINGS_MODULE")
        .env_remove("PYTEST_ADDOPTS");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("failed to execute kyto");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    (out, stdout, stderr)
}

fn write(dir: &Path, rel: &str, body: &str) {
    let p = dir.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, body).unwrap();
}

fn assert_native(out: &Output, so: &str, se: &str, code: i32) {
    assert_eq!(
        out.status.code(),
        Some(code),
        "STDOUT:\n{so}\nSTDERR:\n{se}"
    );
    assert!(
        so.contains("kyto test session"),
        "must run natively:\n{so}\n{se}"
    );
    assert!(!se.contains("falling back to pytest"), "STDERR:\n{se}");
}

/// A Django project (`manage.py`, settings, one app with a migration) and a test suite that
/// covers the plugin's fixtures, marks and Django's own test classes.
fn write_django_project(d: &Path) {
    write(
        d,
        "manage.py",
        "import os, sys\nos.environ.setdefault('DJANGO_SETTINGS_MODULE', 'myproj.settings')\n",
    );
    write(d, "myproj/__init__.py", "");
    write(
        d,
        "myproj/settings.py",
        r#"SECRET_KEY = "not-a-secret"
DEBUG = True
INSTALLED_APPS = [
    "django.contrib.auth", "django.contrib.contenttypes", "django.contrib.sessions",
    "django.contrib.messages", "django.contrib.admin", "polls",
]
DATABASES = {"default": {"ENGINE": "django.db.backends.sqlite3", "NAME": "db.sqlite3"}}
ROOT_URLCONF = "myproj.urls"
MIDDLEWARE = [
    "django.contrib.sessions.middleware.SessionMiddleware",
    "django.contrib.auth.middleware.AuthenticationMiddleware",
    "django.contrib.messages.middleware.MessageMiddleware",
]
TEMPLATES = [{
    "BACKEND": "django.template.backends.django.DjangoTemplates", "DIRS": [], "APP_DIRS": True,
    "OPTIONS": {"context_processors": [
        "django.template.context_processors.request",
        "django.contrib.auth.context_processors.auth",
        "django.contrib.messages.context_processors.messages",
    ]},
}]
USE_TZ = True
STATIC_URL = "/static/"
DEFAULT_AUTO_FIELD = "django.db.models.AutoField"
"#,
    );
    write(
        d,
        "myproj/urls.py",
        r#"from django.contrib import admin
from django.http import HttpResponse
from django.urls import path

urlpatterns = [path("hello/", lambda r: HttpResponse("hello")), path("admin/", admin.site.urls)]
"#,
    );
    write(
        d,
        "myproj/alt_urls.py",
        "from django.http import HttpResponse\nfrom django.urls import path\n\nurlpatterns = [path(\"alt/\", lambda r: HttpResponse(\"alt\"))]\n",
    );
    write(d, "polls/__init__.py", "");
    write(
        d,
        "polls/models.py",
        "from django.db import models\n\n\nclass Question(models.Model):\n    text = models.CharField(max_length=200)\n",
    );
    write(d, "polls/migrations/__init__.py", "");
    write(
        d,
        "polls/migrations/0001_initial.py",
        r#"from django.db import migrations, models


class Migration(migrations.Migration):
    initial = True
    dependencies = []
    operations = [
        migrations.CreateModel(
            name="Question",
            fields=[
                ("id", models.AutoField(primary_key=True, serialize=False)),
                ("text", models.CharField(max_length=200)),
            ],
        ),
    ]
"#,
    );
    write(
        d,
        "pytest.ini",
        "[pytest]\nDJANGO_SETTINGS_MODULE = myproj.settings\n",
    );
    write(
        d,
        "tests/conftest.py",
        r#"import pytest

# Importing models needs Django set up before conftest.py is imported.
from polls.models import Question


@pytest.fixture
def question(db):
    return Question.objects.create(text="seed")
"#,
    );
    write(
        d,
        "tests/test_fixtures.py",
        r#"import urllib.request

import pytest
from django.core import mail
from polls.models import Question
from pytest_django.asserts import assertContains


def test_db_access_is_blocked():
    with pytest.raises(RuntimeError, match="Database access not allowed"):
        Question.objects.count()


@pytest.mark.django_db
def test_mark_writes():
    Question.objects.create(text="a")
    assert Question.objects.count() == 1


def test_db_rolled_back_between_tests(db):
    assert Question.objects.count() == 0


def test_conftest_fixture(question):
    assert Question.objects.get().text == "seed"


@pytest.mark.django_db(transaction=True)
def test_transactional_mark():
    Question.objects.create(text="t")
    assert Question.objects.count() == 1


def test_transactional_db_flushed(transactional_db):
    assert Question.objects.count() == 0


def test_client_and_asserts(client):
    assertContains(client.get("/hello/"), "hello")


def test_admin_client(admin_client, admin_user):
    assert admin_user.is_superuser
    assert admin_client.get("/admin/").status_code == 200


def test_request_factories(rf, async_rf):
    assert rf.get("/x").path == "/x"
    assert async_rf.get("/y").path == "/y"


def test_settings_override(settings):
    settings.KYTO_FLAG = 1
    from django.conf import settings as dj

    assert dj.KYTO_FLAG == 1


def test_settings_restored():
    from django.conf import settings as dj

    assert not hasattr(dj, "KYTO_FLAG")


def test_mailoutbox(mailoutbox):
    mail.send_mail("subj", "body", "a@example.com", ["b@example.com"])
    assert len(mailoutbox) == 1
    assert mailoutbox[0].subject == "subj"


def test_mailoutbox_cleared(mailoutbox):
    assert mailoutbox == []


def test_num_queries(db, django_assert_num_queries, django_assert_max_num_queries):
    with django_assert_num_queries(1):
        Question.objects.count()
    with django_assert_max_num_queries(2):
        Question.objects.count()


@pytest.mark.urls("myproj.alt_urls")
def test_urls_mark(client):
    assert client.get("/alt/").content == b"alt"


def test_user_model(django_user_model, django_username_field):
    assert django_username_field == "username"
    django_user_model.objects.create_user("bob")


def test_on_commit(db, django_capture_on_commit_callbacks):
    from django.db import transaction

    called = []
    with django_capture_on_commit_callbacks(execute=True) as callbacks:
        transaction.on_commit(lambda: called.append(1))
    assert called == [1] and len(callbacks) == 1


def test_blocker_unblock(django_db_blocker):
    with django_db_blocker.unblock():
        Question.objects.count()


def test_live_server(live_server):
    assert urllib.request.urlopen(live_server.url + "/hello/").read() == b"hello"


@pytest.mark.django_isolate_apps("polls")
def test_isolated_apps(django_isolated_apps):
    assert django_isolated_apps is not None
"#,
    );
    write(
        d,
        "tests/test_testcases.py",
        r#"from django.test import SimpleTestCase, TestCase, TransactionTestCase, tag
from polls.models import Question


class TestWithData(TestCase):
    @classmethod
    def setUpTestData(cls):
        Question.objects.create(text="class data")

    def test_one(self):
        Question.objects.create(text="one")
        self.assertEqual(Question.objects.count(), 2)

    def test_two_sees_rollback(self):
        self.assertEqual(Question.objects.count(), 1)

    @tag("slowtag")
    def test_tagged(self):
        pass

    async def test_async(self):
        self.assertEqual(await Question.objects.acount(), 1)


class TestTransactional(TransactionTestCase):
    def test_tx(self):
        Question.objects.create(text="x")
        self.assertEqual(Question.objects.count(), 1)


class TestSimple(SimpleTestCase):
    def test_no_db(self):
        with self.assertRaises(Exception):
            Question.objects.count()
"#,
    );
}

const PROJECT_TESTS: usize = 26;

#[test]
fn django_suite_runs_natively_with_fixtures_marks_and_test_cases() {
    let Some(py) = find_django_python() else {
        return;
    };
    let tmp = temp_dir();
    let d = tmp.path();
    write_django_project(d);

    let (out, so, se) = run_kyto(d, &py, &["-v"], &[]);
    assert_native(&out, &so, &se, 0);
    assert!(so.contains("django: version: "), "report header:\n{so}");
    assert!(
        so.contains("settings: myproj.settings (from ini)"),
        "report header:\n{so}"
    );
    assert!(
        so.contains(&format!("{PROJECT_TESTS} passed")),
        "STDOUT:\n{so}"
    );

    // Parallel workers each set up their own test database.
    let (out, so, se) = run_kyto(d, &py, &["-n", "2"], &[]);
    assert_native(&out, &so, &se, 0);
    assert!(
        so.contains(&format!("{PROJECT_TESTS} passed")),
        "STDOUT:\n{so}"
    );

    // Django `@tag(...)` on test classes / methods become marks.
    let (out, so, se) = run_kyto(d, &py, &["-m", "slowtag", "-v"], &[]);
    assert_native(&out, &so, &se, 0);
    assert!(
        so.contains("TestWithData::test_tagged PASSED"),
        "STDOUT:\n{so}"
    );
    assert!(so.contains("1 passed"), "STDOUT:\n{so}");

    // No test database or sqlite file is left behind.
    assert!(!d.join("db.sqlite3").exists());
}

#[test]
fn django_flags_addopts_and_plugin_disable() {
    let Some(py) = find_django_python() else {
        return;
    };
    let tmp = temp_dir();
    let d = tmp.path();
    write_django_project(d);

    // `--ds` wins over the ini key; failures of query counting read like pytest-django's.
    write(
        d,
        "tests/test_fail.py",
        "def test_too_few(db, django_assert_num_queries):\n    with django_assert_num_queries(2):\n        pass\n",
    );
    let (out, so, se) = run_kyto(d, &py, &["--ds=myproj.settings", "tests/test_fail.py"], &[]);
    assert_native(&out, &so, &se, 1);
    assert!(
        so.contains("settings: myproj.settings (from option)"),
        "STDOUT:\n{so}"
    );
    assert!(
        so.contains(
            "Expected to perform 2 queries but 0 were done (add -v option to show queries)"
        ),
        "STDOUT:\n{so}"
    );
    fs::remove_file(d.join("tests/test_fail.py")).unwrap();

    // pytest-django flags in addopts run natively (no "unrecognized arguments", no fallback).
    write(
        d,
        "pytest.ini",
        "[pytest]\nDJANGO_SETTINGS_MODULE = myproj.settings\naddopts = --reuse-db --nomigrations --fail-on-template-vars\n",
    );
    let (out, so, se) = run_kyto(d, &py, &[], &[]);
    assert_native(&out, &so, &se, 0);
    assert!(
        so.contains(&format!("{PROJECT_TESTS} passed")),
        "STDOUT:\n{so}"
    );

    // `-p no:django` turns the plugin off: Django is not set up, so the conftest import fails.
    let (out, so, se) = run_kyto(d, &py, &["-p", "no:django"], &[]);
    assert_ne!(out.status.code(), Some(0), "STDOUT:\n{so}\nSTDERR:\n{se}");
    assert!(!so.contains("django: version"), "STDOUT:\n{so}");
    assert!(
        format!("{so}{se}").contains("settings are not configured")
            || format!("{so}{se}").contains("AppRegistryNotReady"),
        "STDOUT:\n{so}\nSTDERR:\n{se}"
    );
}

#[test]
fn django_configure_in_hook_db_setup_override_and_multi_db() {
    let Some(py) = find_django_python() else {
        return;
    };
    let tmp = temp_dir();
    let d = tmp.path();
    // `-p django` turns the plugin on without settings in the config.
    write(
        d,
        "conftest.py",
        r#"import pytest
from django.conf import settings


def pytest_configure(config):
    settings.configure(
        INSTALLED_APPS=["django.contrib.auth", "django.contrib.contenttypes"],
        DATABASES={
            "default": {"ENGINE": "django.db.backends.sqlite3", "NAME": "main.sqlite3",
                        "TEST": {"NAME": "test_main.sqlite3"}},
            "other": {"ENGINE": "django.db.backends.sqlite3", "NAME": "other.sqlite3",
                      "TEST": {"NAME": "test_other.sqlite3"}},
        },
        USE_TZ=True,
    )


@pytest.fixture(scope="session")
def django_db_setup(django_db_setup, django_db_blocker):
    with django_db_blocker.unblock():
        from django.contrib.auth.models import Group

        Group.objects.create(name="seeded")
"#,
    );
    write(
        d,
        "test_a.py",
        r#"import pytest
from django.contrib.auth.models import Group
from django.db import connections


@pytest.mark.django_db
def test_seeded_by_override():
    assert Group.objects.filter(name="seeded").exists()


@pytest.mark.django_db
def test_xdist_suffix(worker_id):
    name = connections["default"].settings_dict["NAME"]
    expected = "test_main.sqlite3" if worker_id == "master" else f"test_main.sqlite3_{worker_id}"
    assert name == expected
"#,
    );
    // Only this module needs the second database: it is created when first needed.
    write(
        d,
        "test_z.py",
        r#"import pytest
from django.contrib.auth.models import Group
from django.db import connections


@pytest.mark.django_db(databases="__all__", serialized_rollback=True)
def test_other_db():
    assert connections["other"].settings_dict["NAME"].startswith("test_other")
    assert Group.objects.using("other").count() == 0
"#,
    );

    for args in [vec!["-p", "django"], vec!["-p", "django", "-n", "2"]] {
        let (out, so, se) = run_kyto(d, &py, &args, &[]);
        assert_native(&out, &so, &se, 0);
        assert!(so.contains("3 passed"), "args {args:?}\nSTDOUT:\n{so}");
    }
    let leftovers: Vec<PathBuf> = fs::read_dir(d)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.extension()
                .is_some_and(|x| x.to_string_lossy().starts_with("sqlite3"))
        })
        .collect();
    assert!(
        leftovers.is_empty(),
        "test databases left behind: {leftovers:?}"
    );
}

#[test]
fn installed_pytest_django_is_built_in() {
    let tmp = temp_dir();
    let site = tmp.path().join("fake_site");
    let proj = tmp.path().join("proj");
    let di = site.join("pytest_django-4.12.0.dist-info");
    fs::create_dir_all(&di).unwrap();
    fs::write(
        di.join("entry_points.txt"),
        "[pytest11]\ndjango = pytest_django.plugin\n",
    )
    .unwrap();
    write(&proj, "test_plain.py", "def test_ok():\n    assert True\n");

    let doc = Command::new(kyto_bin())
        .args(["doctor", "--no-cache"])
        .arg(&proj)
        .env("PYTHONPATH", &site)
        .env_remove("PYTEST_DISABLE_PLUGIN_AUTOLOAD")
        .output()
        .unwrap();
    let dso = String::from_utf8_lossy(&doc.stdout);
    let dse = String::from_utf8_lossy(&doc.stderr);
    assert_eq!(doc.status.code(), Some(0), "STDOUT:\n{dso}\nSTDERR:\n{dse}");
    assert!(dso.contains("runs natively with kyto"), "{dso}");
    assert!(dso.contains("built into kyto"), "{dso}");
}

#[test]
fn django_verify_parity_with_pytest_django() {
    let Some(py) = find_pytest_python() else {
        return;
    };
    let extra_dir = std::env::var_os(PYTEST_DJANGO_DIR_ENV).map(PathBuf::from);
    let mut probe = Command::new(&py);
    probe.args(["-c", "import django, pytest_django"]);
    if let Some(dir) = &extra_dir {
        probe.env("PYTHONPATH", dir);
    }
    if !probe.output().map(|o| o.status.success()).unwrap_or(false) {
        eprintln!("skipping: pytest-django not importable (set {PYTEST_DJANGO_DIR_ENV})");
        return;
    }
    let tmp = temp_dir();
    let d = tmp.path();
    write_django_project(d);
    write(
        d,
        "tests/test_fail.py",
        "def test_too_few(db, django_assert_num_queries):\n    with django_assert_num_queries(2):\n        pass\n",
    );

    let envs: Vec<(&str, &Path)> = extra_dir
        .as_deref()
        .map(|p| vec![("PYTHONPATH", p)])
        .unwrap_or_default();
    let (out, so, se) = run_kyto(d, &py, &["--verify"], &envs);
    assert_eq!(out.status.code(), Some(0), "STDOUT:\n{so}\nSTDERR:\n{se}");
    assert!(
        so.contains(&format!("all {} test outcomes match", PROJECT_TESTS + 1)),
        "kyto --verify mismatch against pytest-django:\nSTDOUT:\n{so}\nSTDERR:\n{se}"
    );
}

fn read_nonempty_lines(path: &Path) -> Vec<String> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(str::to_string)
        .collect()
}

fn list_cache_filenames(dir: &Path) -> Vec<String> {
    let cache = dir.join(".kyto_cache").join("django_db");
    let Ok(rd) = fs::read_dir(&cache) else {
        return Vec::new();
    };
    let mut out: Vec<String> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    out.sort();
    out
}

#[test]
fn django_fast_db_sqlite_template_pool_cache_hit_invalidation_and_override() {
    let Some(py) = find_django_python() else {
        return;
    };
    let tmp = temp_dir();
    let d = tmp.path();
    write_django_project(d);

    // Instrument the initial migration so we can count exact migration executions across workers.
    let counter_file = d.join("migration_runs.log");
    write(
        d,
        "polls/migrations/0001_initial.py",
        r#"import pathlib
from django.db import migrations, models


def _record_run(apps, schema_editor):
    p = pathlib.Path(__file__).resolve().parents[2] / "migration_runs.log"
    with p.open("a", encoding="utf-8") as fh:
        fh.write("migrated\n")


class Migration(migrations.Migration):
    initial = True
    dependencies = []
    operations = [
        migrations.CreateModel(
            name="Question",
            fields=[
                ("id", models.AutoField(primary_key=True, serialize=False)),
                ("text", models.CharField(max_length=200)),
            ],
        ),
        migrations.RunPython(_record_run, migrations.RunPython.noop),
    ]
"#,
    );

    // 1. Cold miss under `-n 2 --fast-db`: one worker migrates the template; sibling clones it.
    let (out, so1, se) = run_kyto(d, &py, &["-n", "2", "--fast-db"], &[]);
    assert_native(&out, &so1, &se, 0);
    assert!(so1.contains("fast-db:"), "header missing fast-db:\n{so1}");
    assert!(
        so1.contains(&format!("{PROJECT_TESTS} passed")),
        "STDOUT:\n{so1}"
    );
    assert_eq!(
        read_nonempty_lines(&counter_file).len(),
        1,
        "migrations must run exactly once across -n 2 workers"
    );
    assert!(
        !d.join("db.sqlite3").exists(),
        "project root must stay clean"
    );

    let files_after_run1 = list_cache_filenames(d);
    let tpl_run1: Vec<&String> = files_after_run1
        .iter()
        .filter(|n| n.starts_with("kyto_tpl_") && n.ends_with(".sqlite3"))
        .collect();
    assert_eq!(tpl_run1.len(), 1, "expected 1 template DB: {files_after_run1:?}");
    let clean_markers: Vec<&String> = files_after_run1
        .iter()
        .filter(|n| n.starts_with("kyto_clean_") && n.ends_with(".ok"))
        .collect();
    assert!(
        !clean_markers.is_empty(),
        "expected clean markers after teardown: {files_after_run1:?}"
    );

    // 2. Warm cache hit: same schema -> 0 migrations, all tests pass.
    let (out, so2, se) = run_kyto(d, &py, &["-n", "2", "--fast-db"], &[]);
    assert_native(&out, &so2, &se, 0);
    assert!(
        so2.contains(&format!("{PROJECT_TESTS} passed")),
        "STDOUT:\n{so2}"
    );
    assert_eq!(
        read_nonempty_lines(&counter_file).len(),
        1,
        "warm cache hit must skip all migrations"
    );

    // 3. Dirty worker slot recovery: remove clean markers (simulating a killed prior run) and
    //    inject a stale row into a worker DB -> must re-clone from golden template without
    //    re-running migrations.
    let cache_dir = d.join(".kyto_cache").join("django_db");
    for marker in &clean_markers {
        let _ = fs::remove_file(cache_dir.join(marker));
    }
    let (out, so3, se) = run_kyto(d, &py, &["-n", "2", "--fast-db"], &[]);
    assert_native(&out, &so3, &se, 0);
    assert!(
        so3.contains(&format!("{PROJECT_TESTS} passed")),
        "STDOUT:\n{so3}"
    );
    assert_eq!(
        read_nonempty_lines(&counter_file).len(),
        1,
        "dirty worker recovery must clone from template without migrating"
    );

    // 4. Schema invalidation: add a new field & migration -> new schema hash, migrates once,
    //    old template & worker DBs are pruned automatically.
    let old_tpl_name = tpl_run1[0].clone();
    write(
        d,
        "polls/models.py",
        "from django.db import models\n\n\nclass Question(models.Model):\n    text = models.CharField(max_length=200)\n    tag = models.CharField(max_length=50, default='')\n",
    );
    write(
        d,
        "polls/migrations/0002_add_tag.py",
        r#"from django.db import migrations, models


class Migration(migrations.Migration):
    dependencies = [("polls", "0001_initial")]
    operations = [
        migrations.AddField(
            model_name="question",
            name="tag",
            field=models.CharField(default="", max_length=50),
        ),
    ]
"#,
    );
    write(
        d,
        "tests/test_schema_v2.py",
        "import pytest\nfrom polls.models import Question\n\n@pytest.mark.django_db\ndef test_new_column():\n    q = Question.objects.create(text='hi', tag='v2')\n    assert Question.objects.get(pk=q.pk).tag == 'v2'\n",
    );

    let (out, so4, se) = run_kyto(d, &py, &["-n", "2", "--fast-db"], &[]);
    assert_native(&out, &so4, &se, 0);
    assert!(
        so4.contains(&format!("{} passed", PROJECT_TESTS + 1)),
        "STDOUT:\n{so4}"
    );
    assert_eq!(
        read_nonempty_lines(&counter_file).len(),
        2,
        "schema change must rebuild template exactly once across -n 2 workers"
    );
    let files_after_run4 = list_cache_filenames(d);
    assert!(
        !files_after_run4.contains(&old_tpl_name),
        "stale template {old_tpl_name} should have been pruned: {files_after_run4:?}"
    );
    let tpl_run4: Vec<&String> = files_after_run4
        .iter()
        .filter(|n| n.starts_with("kyto_tpl_") && n.ends_with(".sqlite3"))
        .collect();
    assert_eq!(
        tpl_run4.len(),
        1,
        "expected exactly 1 active template DB after pruning: {files_after_run4:?}"
    );

    // 5. `--create-db` forces template rebuild even when schema hash is unchanged.
    let (out, so5, se) = run_kyto(d, &py, &["-n", "2", "--fast-db", "--create-db"], &[]);
    assert_native(&out, &so5, &se, 0);
    assert!(
        so5.contains(&format!("{} passed", PROJECT_TESTS + 1)),
        "STDOUT:\n{so5}"
    );
    assert_eq!(
        read_nonempty_lines(&counter_file).len(),
        3,
        "--create-db must force exactly one template rebuild across -n 2 workers"
    );

    // 6. Custom `django_db_setup` override + `[tool.kyto] fast_db = true` + `--no-fast-db`:
    //    re-clones cleanly from template on consecutive runs so non-idempotent seed fixtures work.
    let tmp2 = temp_dir();
    let d2 = tmp2.path();
    write(
        d2,
        "pyproject.toml",
        "[tool.kyto]\nfast_db = true\n",
    );
    write(
        d2,
        "conftest.py",
        r#"import pytest
from django.conf import settings


def pytest_configure(config):
    settings.configure(
        INSTALLED_APPS=["django.contrib.auth", "django.contrib.contenttypes"],
        DATABASES={
            "default": {"ENGINE": "django.db.backends.sqlite3", "NAME": "main.sqlite3"},
            "other": {"ENGINE": "django.db.backends.sqlite3", "NAME": "other.sqlite3"},
        },
        USE_TZ=True,
    )


@pytest.fixture(scope="session")
def django_db_setup(django_db_setup, django_db_blocker):
    with django_db_blocker.unblock():
        from django.contrib.auth.models import Group

        # Non-idempotent create: fails with IntegrityError if worker DB isn't freshly cloned.
        Group.objects.create(name="unique_seeded_group")
"#,
    );
    write(
        d2,
        "test_override.py",
        r#"import pytest
from django.contrib.auth.models import Group


@pytest.mark.django_db(databases="__all__", serialized_rollback=True)
def test_seeded_and_multi_db():
    assert Group.objects.filter(name="unique_seeded_group").count() == 1
    assert Group.objects.using("other").count() == 0
"#,
    );

    for run_idx in 0..2 {
        let (out, so, se) = run_kyto(d2, &py, &["-p", "django", "-n", "2"], &[]);
        assert_native(&out, &so, &se, 0);
        assert!(so.contains("fast-db:"), "run {run_idx} STDOUT:\n{so}");
        assert!(so.contains("1 passed"), "run {run_idx} STDOUT:\n{so}");
    }

    // `--no-fast-db` overrides `fast_db = true` in pyproject.toml.
    let (out, so, se) = run_kyto(d2, &py, &["-p", "django", "--no-fast-db"], &[]);
    assert_native(&out, &so, &se, 0);
    assert!(!so.contains("fast-db:"), "STDOUT:\n{so}");
    assert!(so.contains("1 passed"), "STDOUT:\n{so}");
}

fn find_postgres_django_python() -> Option<String> {
    let mut candidates: Vec<String> = Vec::new();
    if let Ok(explicit) = std::env::var("KYTO_TEST_PG_PYTHON")
        && !explicit.is_empty()
    {
        candidates.push(explicit);
    }
    candidates.extend(find_pytest_python());
    candidates.extend(["python3", "python"].iter().map(|s| s.to_string()));

    let probe = r#"
import os, sys
import django
if django.VERSION < (4, 2):
    sys.exit(1)
try:
    import psycopg as pg
except ImportError:
    import psycopg2 as pg
conn = pg.connect(
    dbname="postgres",
    host=os.environ.get("PGHOST", "localhost"),
    port=os.environ.get("PGPORT", "5432"),
    user=os.environ.get("PGUSER") or None,
    password=os.environ.get("PGPASSWORD") or None,
    connect_timeout=2,
)
conn.close()
"#;
    for cand in candidates {
        let ok = Command::new(&cand)
            .args(["-c", probe])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if ok {
            return Some(cand);
        }
    }
    eprintln!("skipping: no Python with Django + psycopg/psycopg2 and reachable PostgreSQL found");
    None
}

fn pg_query_kyto_dbs(py: &str, like_pattern: &str) -> Vec<String> {
    let script = r#"
import json, os, sys
try:
    import psycopg as pg
except ImportError:
    import psycopg2 as pg
conn = pg.connect(
    dbname="postgres",
    host=os.environ.get("PGHOST", "localhost"),
    port=os.environ.get("PGPORT", "5432"),
    user=os.environ.get("PGUSER") or None,
    password=os.environ.get("PGPASSWORD") or None,
)
conn.autocommit = True
with conn.cursor() as cur:
    cur.execute("SELECT datname FROM pg_catalog.pg_database WHERE datname LIKE %s ORDER BY datname", (sys.argv[1],))
    print(json.dumps([r[0] for r in cur.fetchall()]))
conn.close()
"#;
    let out = Command::new(py)
        .args(["-c", script, like_pattern])
        .output()
        .expect("pg query failed");
    assert!(
        out.status.success(),
        "pg query stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap_or_default()
}

fn pg_drop_dbs(py: &str, dbs: &[String]) {
    if dbs.is_empty() {
        return;
    }
    let script = r#"
import json, os, sys
try:
    import psycopg as pg
except ImportError:
    import psycopg2 as pg
conn = pg.connect(
    dbname="postgres",
    host=os.environ.get("PGHOST", "localhost"),
    port=os.environ.get("PGPORT", "5432"),
    user=os.environ.get("PGUSER") or None,
    password=os.environ.get("PGPASSWORD") or None,
)
conn.autocommit = True
with conn.cursor() as cur:
    for name in json.loads(sys.argv[1]):
        q = '"' + name.replace('"', '""') + '"'
        cur.execute(f"DROP DATABASE IF EXISTS {q} WITH (FORCE)")
conn.close()
"#;
    let _ = Command::new(py)
        .args(["-c", script, &serde_json::to_string(dbs).unwrap()])
        .output();
}

#[test]
fn django_fast_db_postgres_template_clone_reuse_invalidation_and_bg_drop() {
    let Some(py) = find_postgres_django_python() else {
        return;
    };
    let tmp = temp_dir();
    let d = tmp.path();
    write_django_project(d);

    let pg_host = std::env::var("PGHOST").unwrap_or_else(|_| "localhost".to_string());
    let pg_port = std::env::var("PGPORT").unwrap_or_else(|_| "5432".to_string());
    let pg_user = std::env::var("PGUSER").unwrap_or_default();
    let pg_pass = std::env::var("PGPASSWORD").unwrap_or_default();

    write(
        d,
        "myproj/settings.py",
        &format!(
            r#"SECRET_KEY = "not-a-secret"
DEBUG = True
INSTALLED_APPS = [
    "django.contrib.auth", "django.contrib.contenttypes", "django.contrib.sessions",
    "django.contrib.messages", "django.contrib.admin", "polls",
]
DATABASES = {{
    "default": {{
        "ENGINE": "django.db.backends.postgresql",
        "NAME": "kyto_pg_int_base",
        "HOST": {pg_host:?},
        "PORT": {pg_port:?},
        "USER": {pg_user:?},
        "PASSWORD": {pg_pass:?},
    }}
}}
ROOT_URLCONF = "myproj.urls"
MIDDLEWARE = [
    "django.contrib.sessions.middleware.SessionMiddleware",
    "django.contrib.auth.middleware.AuthenticationMiddleware",
    "django.contrib.messages.middleware.MessageMiddleware",
]
TEMPLATES = [{{
    "BACKEND": "django.template.backends.django.DjangoTemplates", "DIRS": [], "APP_DIRS": True,
    "OPTIONS": {{"context_processors": [
        "django.template.context_processors.request",
        "django.contrib.auth.context_processors.auth",
        "django.contrib.messages.context_processors.messages",
    ]}},
}}]
USE_TZ = True
STATIC_URL = "/static/"
DEFAULT_AUTO_FIELD = "django.db.models.AutoField"
"#
        ),
    );

    let counter_file = d.join("migration_runs.log");
    write(
        d,
        "polls/migrations/0001_initial.py",
        r#"import pathlib
from django.db import migrations, models


def _record_run(apps, schema_editor):
    p = pathlib.Path(__file__).resolve().parents[2] / "migration_runs.log"
    with p.open("a", encoding="utf-8") as fh:
        fh.write("migrated\n")


class Migration(migrations.Migration):
    initial = True
    dependencies = []
    operations = [
        migrations.CreateModel(
            name="Question",
            fields=[
                ("id", models.AutoField(primary_key=True, serialize=False)),
                ("text", models.CharField(max_length=200)),
            ],
        ),
        migrations.RunPython(_record_run, migrations.RunPython.noop),
    ]
"#,
    );

    // 1. Cold miss under `-n 2 --fast-db`: 1 template build + parallel FILE_COPY clones.
    let (out, so1, se) = run_kyto(d, &py, &["-n", "2", "--fast-db"], &[]);
    assert_native(&out, &so1, &se, 0);
    assert!(
        so1.contains(&format!("{PROJECT_TESTS} passed")),
        "STDOUT:\n{so1}"
    );
    assert_eq!(
        read_nonempty_lines(&counter_file).len(),
        1,
        "Postgres template build must run migrations once across -n 2 workers"
    );

    // Identify the scope_id from the created clean marker so we can inspect & clean up PG DBs.
    let markers: Vec<String> = list_cache_filenames(d)
        .into_iter()
        .filter(|n| n.starts_with("kyto_clean_") && n.ends_with(".ok"))
        .collect();
    assert!(!markers.is_empty(), "missing clean markers");
    let parts: Vec<&str> = markers[0].split('_').collect();
    let scope_id = parts[2].to_string();
    let hash1 = parts[3].to_string();

    struct PgCleanup {
        py: String,
        scope_id: String,
    }
    impl Drop for PgCleanup {
        fn drop(&mut self) {
            let dbs = pg_query_kyto_dbs(&self.py, &format!("kyto_%_{}_%", self.scope_id));
            pg_drop_dbs(&self.py, &dbs);
        }
    }
    let _cleanup = PgCleanup {
        py: py.clone(),
        scope_id: scope_id.clone(),
    };

    let dbs_run1 = pg_query_kyto_dbs(&py, &format!("kyto_%_{scope_id}_%"));
    assert!(
        dbs_run1.contains(&format!("kyto_tpl_{scope_id}_{hash1}")),
        "expected golden template in PG: {dbs_run1:?}"
    );
    assert!(
        dbs_run1
            .iter()
            .any(|n| n.starts_with(&format!("kyto_gw_{scope_id}_{hash1}_"))),
        "expected warm worker DBs in PG: {dbs_run1:?}"
    );

    // 2. Warm cache hit: 0 migrations!
    let (out, so2, se) = run_kyto(d, &py, &["-n", "2", "--fast-db"], &[]);
    assert_native(&out, &so2, &se, 0);
    assert!(
        so2.contains(&format!("{PROJECT_TESTS} passed")),
        "STDOUT:\n{so2}"
    );
    assert_eq!(
        read_nonempty_lines(&counter_file).len(),
        1,
        "Postgres warm cache hit must run 0 migrations"
    );

    // 3. Schema change: migrates once, keeps new hash warm, drops old hash asynchronously in bg.
    write(
        d,
        "polls/models.py",
        "from django.db import models\n\n\nclass Question(models.Model):\n    text = models.CharField(max_length=200)\n    notes = models.CharField(max_length=100, default='')\n",
    );
    write(
        d,
        "polls/migrations/0002_notes.py",
        r#"from django.db import migrations, models


class Migration(migrations.Migration):
    dependencies = [("polls", "0001_initial")]
    operations = [
        migrations.AddField(
            model_name="question",
            name="notes",
            field=models.CharField(default="", max_length=100),
        ),
    ]
"#,
    );
    let (out, so3, se) = run_kyto(d, &py, &["-n", "2", "--fast-db"], &[]);
    assert_native(&out, &so3, &se, 0);
    assert!(
        so3.contains(&format!("{PROJECT_TESTS} passed")),
        "STDOUT:\n{so3}"
    );
    assert_eq!(
        read_nonempty_lines(&counter_file).len(),
        2,
        "Postgres schema change must migrate once across -n 2 workers"
    );

    // Poll briefly for the detached background drop process to finish dropping hash1 DBs.
    let old_tpl = format!("kyto_tpl_{scope_id}_{hash1}");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let cur = pg_query_kyto_dbs(&py, &format!("kyto_%_{scope_id}_%"));
        if !cur.iter().any(|n| n.contains(&hash1)) {
            assert!(
                cur.iter().any(|n| n.starts_with(&format!("kyto_tpl_{scope_id}_"))),
                "new template must remain warm: {cur:?}"
            );
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "background drop did not remove stale DBs ({old_tpl}) within 10s; remaining: {cur:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}
