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
    assert_eq!(
        tpl_run1.len(),
        1,
        "expected 1 template DB: {files_after_run1:?}"
    );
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
    write(d2, "pyproject.toml", "[tool.kyto]\nfast_db = true\n");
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
                cur.iter()
                    .any(|n| n.starts_with(&format!("kyto_tpl_{scope_id}_"))),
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

#[test]
fn django_fast_db_dirty_table_flush_sqlite_and_sql_classifier() {
    let Some(py) = find_django_python() else {
        return;
    };
    let tmp = temp_dir();
    let d = tmp.path();

    write(
        d,
        "manage.py",
        "import os\nos.environ.setdefault('DJANGO_SETTINGS_MODULE', 'myproj.settings')\n",
    );
    write(
        d,
        "pytest.ini",
        "[pytest]\nDJANGO_SETTINGS_MODULE = myproj.settings\n",
    );
    write(d, "myproj/__init__.py", "");
    write(
        d,
        "myproj/settings.py",
        r#"SECRET_KEY = "not-a-secret"
DEBUG = True
INSTALLED_APPS = [
    "django.contrib.auth",
    "django.contrib.contenttypes",
    "django.contrib.sessions",
    "polls",
]
DATABASES = {
    "default": {"ENGINE": "django.db.backends.sqlite3", "NAME": "main.sqlite3"},
    "other": {"ENGINE": "django.db.backends.sqlite3", "NAME": "other.sqlite3"},
}
ROOT_URLCONF = "myproj.urls"
USE_TZ = True
DEFAULT_AUTO_FIELD = "django.db.models.AutoField"
"#,
    );
    write(d, "myproj/urls.py", "urlpatterns = []\n");
    write(d, "polls/__init__.py", "");
    write(
        d,
        "polls/models.py",
        r#"from django.db import models


class Question(models.Model):
    text = models.CharField(max_length=200)


class Choice(models.Model):
    question = models.ForeignKey(Question, on_delete=models.CASCADE)
    label = models.CharField(max_length=100)


class AuditLog(models.Model):
    note = models.CharField(max_length=200)
"#,
    );
    write(d, "polls/migrations/__init__.py", "");
    write(
        d,
        "polls/migrations/0001_initial.py",
        r#"from django.db import migrations, models
import django.db.models.deletion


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
        migrations.CreateModel(
            name="Choice",
            fields=[
                ("id", models.AutoField(primary_key=True, serialize=False)),
                ("label", models.CharField(max_length=100)),
                (
                    "question",
                    models.ForeignKey(
                        on_delete=django.db.models.deletion.CASCADE,
                        to="polls.question",
                    ),
                ),
            ],
        ),
        migrations.CreateModel(
            name="AuditLog",
            fields=[
                ("id", models.AutoField(primary_key=True, serialize=False)),
                ("note", models.CharField(max_length=200)),
            ],
        ),
    ]
"#,
    );
    write(
        d,
        "polls/fixtures/sample.json",
        r#"[{"model": "polls.question", "pk": 42, "fields": {"text": "from-fixture"}}]"#,
    );

    // 1. Unit tests for `classify_sql` covering fast paths, comments, CTEs, multi-statement, DDL.
    write(
        d,
        "tests/test_classifier.py",
        r#"from kyto_worker.django_dirty_flush import classify_sql


def test_classify_reads_and_tx_control():
    for sql in (
        'SELECT "polls_question"."id" FROM "polls_question" WHERE "text" = \'hello\'',
        "SELECT * FROM polls_question WHERE text = 'INSERT INTO foo; DROP TABLE bar'",
        "SELECT * FROM polls_question WHERE text = 'go into town'",
        "/* leading comment */ SELECT 1",
        "-- line comment\nSELECT 1;",
        "BEGIN",
        "COMMIT",
        "ROLLBACK",
        "SAVEPOINT s1",
        "RELEASE SAVEPOINT s1",
        "SET TIME ZONE 'UTC'",
        "PRAGMA foreign_keys = ON",
        "EXPLAIN SELECT * FROM polls_question",
        "WITH cte AS (SELECT 1 AS n) SELECT * FROM cte",
    ):
        res = classify_sql(sql)
        assert not res.tables and not res.fallback and not res.schema_changed, (sql, res.tables, res.fallback, res.schema_changed)


def test_classify_dml_and_comments():
    r = classify_sql('INSERT INTO "polls_question" ("text") VALUES (%s) RETURNING "polls_question"."id"')
    assert r.tables == ((None, "polls_question", True),) and not r.fallback

    r = classify_sql("INSERT INTO polls_question (text) VALUES ('a; DROP TABLE b')")
    assert r.tables == ((None, "polls_question", False),) and not r.fallback

    r = classify_sql('/* c */ UPDATE "polls_question" SET "text" = %s WHERE id = %s')
    assert r.tables == ((None, "polls_question", True),) and not r.fallback

    r = classify_sql('DELETE FROM "polls_choice" WHERE id = %s')
    assert r.tables == ((None, "polls_choice", True),) and not r.fallback

    r = classify_sql('INSERT INTO "public"."polls_question" (text) VALUES (%s)')
    assert r.tables == (("public", "polls_question", True),) and not r.fallback

    r = classify_sql("SELECT 1; INSERT INTO polls_question (text) VALUES ('x'); UPDATE polls_auditlog SET note='y'")
    assert r.tables == ((None, "polls_question", False), (None, "polls_auditlog", False)) and not r.fallback

    r = classify_sql('TRUNCATE TABLE "polls_question", polls_choice CASCADE')
    assert r.tables == ((None, "polls_question", True), (None, "polls_choice", False)) and not r.fallback

    r = classify_sql("INSERT INTO polls_question (text) VALUES ($$semi; DROP TABLE x$$)")
    assert r.tables == ((None, "polls_question", False),) and not r.fallback


def test_classify_fallbacks_and_ddl():
    for sql in (
        "SELECT * INTO new_tbl FROM polls_question",
        "SELECT set_config('search_path', 'tenant1', false)",
        "SET search_path TO tenant1, public",
        "RESET search_path",
        "WITH ins AS (INSERT INTO polls_question (text) VALUES ('x') RETURNING *) SELECT * FROM ins",
        "EXPLAIN ANALYZE INSERT INTO polls_question (text) VALUES ('x')",
        "DO $$ BEGIN INSERT INTO polls_question (text) VALUES ('x'); END $$;",
        "CALL my_proc(1)",
        "COPY polls_question FROM STDIN",
        "UPDATE a, b SET a.x = 1",
        "DELETE a FROM a JOIN b ON a.id = b.id",
        "PRAGMA writable_schema = ON",
        "SELECT 'unterminated",
        object(),
    ):
        res = classify_sql(sql)
        assert res.fallback, f"expected fallback for: {sql!r}"

    for ddl in (
        "CREATE TABLE tmp_x (id int)",
        "CREATE SCHEMA tenant2",
        "ALTER TABLE polls_question ADD COLUMN extra text",
        "DROP TABLE polls_auditlog",
        "SELECT 1; ALTER TABLE polls_question ADD COLUMN z int",
    ):
        res = classify_sql(ddl)
        assert res.fallback and res.schema_changed, f"expected DDL fallback for: {ddl!r}"
"#,
    );

    // 2. End-to-end transactional tests exercising fast-path skip, selective dirty flush,
    //    FK cascade, reset_sequences, loaddata fixtures, multi-DB, background threads,
    //    async/sync_to_async, seeded ContentType fallback, user trigger fallback, and DDL fallback.
    write(
        d,
        "tests/test_dirty_flush.py",
        r#"import threading
import pytest
from django.contrib.contenttypes.models import ContentType
from django.db import connection, connections
from django.test import TransactionTestCase
from kyto_worker.django_dirty_flush import get_dirty_flush_stats
from polls.models import AuditLog, Choice, Question


def _delta(before):
    after = get_dirty_flush_stats()
    return {k: after[k] - before[k] for k in after}


# Remember: stats are updated during teardown of the PREVIOUS test, so we verify isolation
# and cumulative stats across ordered tests in a single worker.
_SNAPSHOT = {}


@pytest.mark.django_db(transaction=True)
def test_01_readonly_skips_flush(django_assert_num_queries):
    _SNAPSHOT["start"] = get_dirty_flush_stats()
    with django_assert_num_queries(1):
        assert Question.objects.count() == 0
    assert ContentType.objects.count() > 0


@pytest.mark.django_db(transaction=True)
def test_02_single_table_write_dirty_flushes():
    d = _delta(_SNAPSHOT["start"])
    assert d["skipped"] == 1 and d["dirty_flushed"] == 0 and d["full_flushed"] == 0, d
    _SNAPSHOT["after_01"] = get_dirty_flush_stats()
    q = Question.objects.create(text="q1")
    Choice.objects.create(question=q, label="c1")
    assert Question.objects.count() == 1
    assert Choice.objects.count() == 1


@pytest.mark.django_db(transaction=True)
def test_03_verify_02_cleaned_and_test_reset_sequences():
    d = _delta(_SNAPSHOT["after_01"])
    assert d["dirty_flushed"] == 1 and d["full_flushed"] == 0, d
    assert Question.objects.count() == 0
    assert Choice.objects.count() == 0
    assert ContentType.objects.count() > 0


@pytest.mark.django_db(transaction=True, reset_sequences=True)
def test_04_reset_sequences_fast_path():
    _SNAPSHOT["before_04"] = get_dirty_flush_stats()
    q = Question.objects.create(text="seq1")
    assert q.pk == 1


@pytest.mark.django_db(transaction=True, databases="__all__")
def test_05_multidb_tracks_per_alias():
    d = _delta(_SNAPSHOT["before_04"])
    assert d["dirty_flushed"] == 1 and d["full_flushed"] == 0, d
    assert Question.objects.count() == 0

    _SNAPSHOT["before_05"] = get_dirty_flush_stats()
    # Write only to `default`, leave `other` untouched.
    Question.objects.using("default").create(text="only-default")
    assert Question.objects.using("other").count() == 0


@pytest.mark.django_db(transaction=True, databases="__all__")
def test_06_verify_05_multidb_and_thread_write():
    d = _delta(_SNAPSHOT["before_05"])
    # `default` was dirty_flushed, `other` was skipped!
    assert d["dirty_flushed"] == 1 and d["skipped"] == 1 and d["full_flushed"] == 0, d
    assert Question.objects.using("default").count() == 0

    # Write from a background thread (separate thread-local Django connection, like LiveServerThread).
    _SNAPSHOT["before_06"] = get_dirty_flush_stats()
    err = []

    def _worker():
        try:
            Question.objects.create(text="from-thread")
        except BaseException as exc:
            err.append(exc)
        finally:
            connections.close_all()

    t = threading.Thread(target=_worker)
    t.start()
    t.join()
    assert not err, err
    assert Question.objects.count() == 1


@pytest.mark.django_db(transaction=True)
def test_07_verify_thread_write_flushed_and_test_async():
    d = _delta(_SNAPSHOT["before_06"])
    assert d["dirty_flushed"] == 1 and d["full_flushed"] == 0, d
    assert Question.objects.count() == 0


@pytest.mark.django_db(transaction=True)
async def test_08_async_acreate_captured():
    _SNAPSHOT["before_08"] = get_dirty_flush_stats()
    await Question.objects.acreate(text="from-async")
    assert await Question.objects.acount() == 1


@pytest.mark.django_db(transaction=True)
def test_09_verify_async_flushed_and_touch_seeded_table():
    d = _delta(_SNAPSHOT["before_08"])
    assert d["dirty_flushed"] == 1 and d["full_flushed"] == 0, d
    assert Question.objects.count() == 0

    # Writing to `django_content_type` (a post_migrate seeded table) must fall back to full flush
    # so `emit_post_migrate_signal` restores default ContentTypes cleanly.
    _SNAPSHOT["before_09"] = get_dirty_flush_stats()
    ContentType.objects.create(app_label="fake_app", model="fake_model")


@pytest.mark.django_db(transaction=True)
def test_10_verify_seeded_fallback_restored_contenttypes():
    d = _delta(_SNAPSHOT["before_09"])
    assert d["full_flushed"] == 1 and d["dirty_flushed"] == 0, d
    assert not ContentType.objects.filter(app_label="fake_app").exists()
    assert ContentType.objects.filter(app_label="polls", model="question").exists()


class TestDirtyTransactionTestCase(TransactionTestCase):
    fixtures = ["sample.json"]

    def test_a_fixture_loaded_and_tracked(self):
        self.__class__._snap = get_dirty_flush_stats()
        assert Question.objects.filter(pk=42, text="from-fixture").exists()

    def test_b_fixture_dirty_flushed_and_reloaded(self):
        d = _delta(self.__class__._snap)
        assert d["dirty_flushed"] == 1 and d["full_flushed"] == 0, d
        assert Question.objects.count() == 1
        assert Question.objects.get(pk=42).text == "from-fixture"


class TestPlainReadonlyTransactionTestCase(TransactionTestCase):
    def test_a_readonly(self):
        self.__class__._snap = get_dirty_flush_stats()
        assert Question.objects.count() == 0

    def test_b_verified_skipped(self):
        d = _delta(self.__class__._snap)
        assert d["skipped"] == 1 and d["dirty_flushed"] == 0 and d["full_flushed"] == 0, d


@pytest.mark.django_db(transaction=True)
def test_11_ddl_and_trigger_fallback():
    _SNAPSHOT["before_11"] = get_dirty_flush_stats()
    with connection.cursor() as cur:
        cur.execute(
            """
            CREATE TRIGGER trg_audit_to_question
            AFTER INSERT ON polls_auditlog
            BEGIN
                INSERT INTO polls_question (text) VALUES (NEW.note);
            END;
            """
        )
    # Trigger creation is DDL -> triggers full flush AND invalidates cached metadata.
    AuditLog.objects.create(note="triggered-1")
    assert Question.objects.filter(text="triggered-1").exists()


@pytest.mark.django_db(transaction=True)
def test_12_trigger_table_write_falls_back_to_full_flush():
    d = _delta(_SNAPSHOT["before_11"])
    assert d["full_flushed"] == 1, d
    assert Question.objects.count() == 0
    assert AuditLog.objects.count() == 0

    # Now `trg_audit_to_question` already exists on `polls_auditlog`. Metadata rebuild sees it
    # in `user_trigger_tables`, so inserting into `polls_auditlog` must fall back to full flush
    # and clean up the side-effect row in `polls_question`!
    _SNAPSHOT["before_12"] = get_dirty_flush_stats()
    AuditLog.objects.create(note="triggered-2")
    assert Question.objects.filter(text="triggered-2").exists()


@pytest.mark.django_db(transaction=True)
def test_13_verify_trigger_side_effect_flushed():
    d = _delta(_SNAPSHOT["before_12"])
    assert d["full_flushed"] == 1 and d["dirty_flushed"] == 0, d
    assert Question.objects.count() == 0
    assert AuditLog.objects.count() == 0
    # Drop the trigger (DDL) so we also test ddl_dirty_aliases skips clean marker.
    with connection.cursor() as cur:
        cur.execute("DROP TRIGGER IF EXISTS trg_audit_to_question")
"#,
    );

    // Run sequentially (single worker) with `--fast-db` so ordered stats assertions are exact.
    let (out, so, se) = run_kyto(d, &py, &["--fast-db"], &[]);
    assert_native(&out, &so, &se, 0);
    assert!(so.contains("20 passed"), "STDOUT:\n{so}\nSTDERR:\n{se}");

    // Because test_11/test_13 ran DDL, the clean marker for `default` must NOT have been written
    // (so the next `--fast-db` run re-clones from the pristine golden template).
    let cache_files = list_cache_filenames(d);
    let clean_markers: Vec<&String> = cache_files
        .iter()
        .filter(|n| n.starts_with("kyto_clean_") && n.ends_with(".ok"))
        .collect();
    // Only `other` (which saw no DDL) should have a clean marker; `default` must not.
    assert!(
        clean_markers.len() <= 1,
        "DDL-dirty alias must not receive a clean marker: {cache_files:?}"
    );

    // Next run with `--fast-db` re-clones cleanly from template and passes again!
    let (out, so2, se2) = run_kyto(d, &py, &["--fast-db"], &[]);
    assert_native(&out, &so2, &se2, 0);
    assert!(so2.contains("20 passed"), "STDOUT:\n{so2}\nSTDERR:\n{se2}");

    // Without `--fast-db`, dirty-table flush stays disabled and standard Django flush runs.
    write(
        d,
        "tests/test_no_fast_db.py",
        r#"import pytest
from kyto_worker.django_dirty_flush import get_dirty_flush_stats
from polls.models import Question


@pytest.mark.django_db(transaction=True)
def test_disabled_without_fast_db_1():
    Question.objects.create(text="std")


@pytest.mark.django_db(transaction=True)
def test_disabled_without_fast_db_2():
    assert Question.objects.count() == 0
    assert get_dirty_flush_stats() == {"skipped": 0, "dirty_flushed": 0, "full_flushed": 0}
"#,
    );
    let (out, so3, se3) = run_kyto(d, &py, &["tests/test_no_fast_db.py"], &[]);
    assert_native(&out, &so3, &se3, 0);
    assert!(so3.contains("2 passed"), "STDOUT:\n{so3}\nSTDERR:\n{se3}");
}

#[test]
fn django_fast_db_dirty_table_flush_postgres() {
    let Some(py) = find_postgres_django_python() else {
        return;
    };
    let tmp = temp_dir();
    let d = tmp.path();

    let pg_host = std::env::var("PGHOST").unwrap_or_else(|_| "localhost".to_string());
    let pg_port = std::env::var("PGPORT").unwrap_or_else(|_| "5432".to_string());
    let pg_user = std::env::var("PGUSER").unwrap_or_default();
    let pg_pass = std::env::var("PGPASSWORD").unwrap_or_default();

    write(
        d,
        "manage.py",
        "import os\nos.environ.setdefault('DJANGO_SETTINGS_MODULE', 'myproj.settings')\n",
    );
    write(
        d,
        "pytest.ini",
        "[pytest]\nDJANGO_SETTINGS_MODULE = myproj.settings\n",
    );
    write(d, "myproj/__init__.py", "");
    write(
        d,
        "myproj/settings.py",
        &format!(
            r#"SECRET_KEY = "not-a-secret"
DEBUG = True
INSTALLED_APPS = [
    "django.contrib.auth",
    "django.contrib.contenttypes",
    "polls",
]
DATABASES = {{
    "default": {{
        "ENGINE": "django.db.backends.postgresql",
        "NAME": "kyto_pg_dirty_flush_base",
        "HOST": {pg_host:?},
        "PORT": {pg_port:?},
        "USER": {pg_user:?},
        "PASSWORD": {pg_pass:?},
    }}
}}
ROOT_URLCONF = "myproj.urls"
USE_TZ = True
DEFAULT_AUTO_FIELD = "django.db.models.AutoField"
"#
        ),
    );
    write(d, "myproj/urls.py", "urlpatterns = []\n");
    write(d, "polls/__init__.py", "");
    write(
        d,
        "polls/models.py",
        r#"from django.db import models


class Question(models.Model):
    text = models.CharField(max_length=200)


class Choice(models.Model):
    question = models.ForeignKey(Question, on_delete=models.CASCADE)
    label = models.CharField(max_length=100)


class AuditLog(models.Model):
    note = models.CharField(max_length=200)
"#,
    );
    write(d, "polls/migrations/__init__.py", "");
    write(
        d,
        "polls/migrations/0001_initial.py",
        r#"from django.db import migrations, models
import django.db.models.deletion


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
        migrations.CreateModel(
            name="Choice",
            fields=[
                ("id", models.AutoField(primary_key=True, serialize=False)),
                ("label", models.CharField(max_length=100)),
                (
                    "question",
                    models.ForeignKey(
                        on_delete=django.db.models.deletion.CASCADE,
                        to="polls.question",
                    ),
                ),
            ],
        ),
        migrations.CreateModel(
            name="AuditLog",
            fields=[
                ("id", models.AutoField(primary_key=True, serialize=False)),
                ("note", models.CharField(max_length=200)),
            ],
        ),
    ]
"#,
    );

    write(
        d,
        "tests/test_pg_dirty_flush.py",
        r#"import pytest
from django.contrib.contenttypes.models import ContentType
from django.db import connection
from kyto_worker.django_dirty_flush import get_dirty_flush_stats
from polls.models import AuditLog, Choice, Question

_SNAP = {}


def _delta(before):
    after = get_dirty_flush_stats()
    return {k: after[k] - before[k] for k in after}


@pytest.mark.django_db(transaction=True)
def test_01_pg_readonly_skips():
    _SNAP["01"] = get_dirty_flush_stats()
    assert Question.objects.count() == 0


@pytest.mark.django_db(transaction=True)
def test_02_pg_dirty_truncate_cascade():
    d = _delta(_SNAP["01"])
    assert d["skipped"] == 1 and d["dirty_flushed"] == 0 and d["full_flushed"] == 0, d
    _SNAP["02"] = get_dirty_flush_stats()
    q = Question.objects.create(text="pg-q1")
    Choice.objects.create(question=q, label="pg-c1")


@pytest.mark.django_db(transaction=True, reset_sequences=True)
def test_03_pg_reset_sequences_and_dirty_flush():
    d = _delta(_SNAP["02"])
    assert d["dirty_flushed"] == 1 and d["full_flushed"] == 0, d
    assert Question.objects.count() == 0
    assert Choice.objects.count() == 0
    _SNAP["03"] = get_dirty_flush_stats()
    q = Question.objects.create(text="pg-seq")
    assert q.pk == 1


@pytest.mark.django_db(transaction=True)
def test_04_pg_seeded_contenttype_fallback():
    d = _delta(_SNAP["03"])
    assert d["dirty_flushed"] == 1 and d["full_flushed"] == 0, d
    # RESTART IDENTITY was applied on `polls_question` since test_03 had reset_sequences=True.
    assert Question.objects.count() == 0
    _SNAP["04"] = get_dirty_flush_stats()
    ContentType.objects.create(app_label="pg_fake", model="pg_fake")


@pytest.mark.django_db(transaction=True)
def test_05_pg_search_path_and_do_block_fallback():
    d = _delta(_SNAP["04"])
    assert d["full_flushed"] == 1, d
    assert not ContentType.objects.filter(app_label="pg_fake").exists()
    assert ContentType.objects.filter(app_label="polls", model="question").exists()

    _SNAP["05"] = get_dirty_flush_stats()
    with connection.cursor() as cur:
        cur.execute("SET search_path TO public")
        cur.execute("DO $$ BEGIN INSERT INTO polls_question (text) VALUES ('from-do'); END $$;")
    assert Question.objects.filter(text="from-do").exists()


@pytest.mark.django_db(transaction=True)
def test_06_pg_trigger_and_ddl_fallback():
    d = _delta(_SNAP["05"])
    assert d["full_flushed"] == 1, d
    assert Question.objects.count() == 0

    _SNAP["06"] = get_dirty_flush_stats()
    with connection.cursor() as cur:
        cur.execute(
            """
            CREATE OR REPLACE FUNCTION trg_audit_fn() RETURNS trigger AS $$
            BEGIN
                INSERT INTO polls_question (text) VALUES (NEW.note);
                RETURN NEW;
            END;
            $$ LANGUAGE plpgsql;
            CREATE TRIGGER trg_pg_audit
            AFTER INSERT ON polls_auditlog
            FOR EACH ROW EXECUTE FUNCTION trg_audit_fn();
            """
        )
    AuditLog.objects.create(note="pg-trig-1")


@pytest.mark.django_db(transaction=True)
def test_07_pg_existing_trigger_forces_fallback():
    d = _delta(_SNAP["06"])
    assert d["full_flushed"] == 1, d
    assert Question.objects.count() == 0

    _SNAP["07"] = get_dirty_flush_stats()
    AuditLog.objects.create(note="pg-trig-2")
    assert Question.objects.filter(text="pg-trig-2").exists()


@pytest.mark.django_db(transaction=True)
def test_08_pg_verify_trigger_cleaned():
    d = _delta(_SNAP["07"])
    assert d["full_flushed"] == 1 and d["dirty_flushed"] == 0, d
    assert Question.objects.count() == 0
    assert AuditLog.objects.count() == 0
"#,
    );

    // Ensure cleanup of PG DBs created for this temp dir even on failure.
    let (out, so, se) = run_kyto(d, &py, &["--fast-db"], &[]);

    // Extract scope_id from cache dir or PG DBs and clean up after assertions.
    let scope_dbs = pg_query_kyto_dbs(&py, "kyto_%");
    let mut cleanup_dbs: Vec<String> = Vec::new();
    // We can identify our scope via the template/worker DBs created in this temp project by
    // computing or finding the marker/meta — wait, test_06 ran DDL so there's no clean marker!
    // Querying the scope_id directly via python matches `_compute_scope_id` cleanly.
    let scope_out = Command::new(&py)
        .args([
            "-c",
            r#"import hashlib, os, sys
root = os.path.realpath(sys.argv[1])
host, port = sys.argv[2], sys.argv[3]
payload = f"{root}\0default\0postgresql\0kyto_pg_dirty_flush_base\0{host}\0{port}".encode()
print(hashlib.blake2b(payload, digest_size=16).hexdigest()[:8])
"#,
            &d.to_string_lossy(),
            &pg_host,
            &pg_port,
        ])
        .output()
        .expect("compute scope_id");
    let scope_id = String::from_utf8_lossy(&scope_out.stdout)
        .trim()
        .to_string();
    for db in scope_dbs {
        if db.contains(&format!("_{scope_id}_")) {
            cleanup_dbs.push(db);
        }
    }
    struct PgDropGuard {
        py: String,
        dbs: Vec<String>,
    }
    impl Drop for PgDropGuard {
        fn drop(&mut self) {
            pg_drop_dbs(&self.py, &self.dbs);
        }
    }
    let _guard = PgDropGuard {
        py: py.clone(),
        dbs: cleanup_dbs,
    };

    assert_native(&out, &so, &se, 0);
    assert!(so.contains("8 passed"), "STDOUT:\n{so}\nSTDERR:\n{se}");
}

#[test]
fn django_lazy_atomic_cached_testcase_and_savepoint_pool_sqlite() {
    let Some(py) = find_django_python() else {
        return;
    };
    let tmp = temp_dir();
    let d = tmp.path();

    write(
        d,
        "manage.py",
        "import os\nos.environ.setdefault('DJANGO_SETTINGS_MODULE', 'myproj.settings')\n",
    );
    write(
        d,
        "pytest.ini",
        "[pytest]\nDJANGO_SETTINGS_MODULE = myproj.settings\n",
    );
    write(d, "myproj/__init__.py", "");
    write(d, "myproj/urls.py", "urlpatterns = []\n");
    write(
        d,
        "myproj/settings.py",
        r#"import pathlib

BASE_DIR = pathlib.Path(__file__).resolve().parent.parent
SECRET_KEY = "not-a-secret"
DEBUG = True
INSTALLED_APPS = [
    "django.contrib.contenttypes",
    "polls",
]
DATABASES = {
    "default": {
        "ENGINE": "django.db.backends.sqlite3",
        "NAME": str(BASE_DIR / "default.sqlite3"),
        "TEST": {"NAME": str(BASE_DIR / "test_default.sqlite3")},
    },
    "secondary": {
        "ENGINE": "django.db.backends.sqlite3",
        "NAME": str(BASE_DIR / "secondary.sqlite3"),
        "TEST": {"NAME": str(BASE_DIR / "test_secondary.sqlite3")},
    },
    "replica": {
        "ENGINE": "django.db.backends.sqlite3",
        "NAME": str(BASE_DIR / "default.sqlite3"),
        "TEST": {"MIRROR": "default"},
    },
}
ROOT_URLCONF = "myproj.urls"
USE_TZ = True
DEFAULT_AUTO_FIELD = "django.db.models.AutoField"
"#,
    );
    write(d, "polls/__init__.py", "");
    write(
        d,
        "polls/models.py",
        r#"from django.db import models


class Question(models.Model):
    text = models.CharField(max_length=200)


class Choice(models.Model):
    question = models.ForeignKey(Question, on_delete=models.CASCADE)
    label = models.CharField(max_length=200)
"#,
    );
    write(d, "polls/migrations/__init__.py", "");
    write(
        d,
        "polls/migrations/0001_initial.py",
        r#"from django.db import migrations, models
import django.db.models.deletion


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
        migrations.CreateModel(
            name="Choice",
            fields=[
                ("id", models.AutoField(primary_key=True, serialize=False)),
                ("label", models.CharField(max_length=200)),
                (
                    "question",
                    models.ForeignKey(
                        on_delete=django.db.models.deletion.CASCADE,
                        to="polls.question",
                    ),
                ),
            ],
        ),
    ]
"#,
    );

    write(
        d,
        "tests/test_tx_pool.py",
        r#"import pytest
from django.core import mail
from django.db import ProgrammingError, connection, connections, transaction
from django.test import TestCase, TransactionTestCase
from django.test.testcases import DatabaseOperationForbidden
from kyto_worker.django_tx_pool import get_tx_pool_stats, reset_tx_pool_stats
from polls.models import Question

_SNAP = {}


def _delta(snap):
    now = get_tx_pool_stats()
    return {k: now[k] - snap[k] for k in now}


@pytest.mark.django_db(databases=("default", "secondary"))
def test_01_lazy_both_untouched():
    reset_tx_pool_stats()
    _SNAP["01"] = get_tx_pool_stats()
    # Both aliases appear inside atomic blocks with autocommit=False without connecting/BEGIN.
    assert connections["default"].in_atomic_block is True
    assert connections["secondary"].in_atomic_block is True
    assert transaction.get_autocommit("default") is False
    assert transaction.get_autocommit("secondary") is False
    # Register an on_commit callback without running any SQL; teardown must clear it.
    transaction.on_commit(lambda: None, using="default")


@pytest.mark.django_db(databases=("default", "secondary"))
def test_02_lazy_only_default_materializes():
    d = _delta(_SNAP["01"])
    assert d["lazy_skipped"] == 2, d
    assert d["outer_created"] == 0, d
    assert d["cached_cls_hits"] == 1, d
    # on_commit callback from test_01 was cleared cleanly.
    assert connections["default"].run_on_commit == []

    _SNAP["02"] = get_tx_pool_stats()
    Question.objects.create(text="only-default")
    assert Question.objects.count() == 1


@pytest.mark.django_db(databases=("default", "secondary"))
def test_03_pool_reused_and_secondary_still_lazy():
    d = _delta(_SNAP["02"])
    assert d["outer_created"] == 1, d
    assert d["savepoint_reused"] == 1, d
    assert d["lazy_skipped"] == 1, d  # secondary was never materialized!
    assert d["cached_cls_hits"] == 1, d
    assert Question.objects.count() == 0

    _SNAP["03"] = get_tx_pool_stats()
    Question.objects.create(text="pooled-write-2")
    assert Question.objects.count() == 1


@pytest.mark.django_db(databases=("default", "secondary"))
def test_04_clean_skip_when_already_pooled_but_untouched():
    d = _delta(_SNAP["03"])
    assert d["outer_created"] == 0, d
    assert d["savepoint_reused"] == 1, d
    assert d["lazy_skipped"] == 1, d
    _SNAP["04"] = get_tx_pool_stats()
    # Mocked test: zero queries on both aliases!
    assert connections["default"].in_atomic_block is True


@pytest.mark.django_db(databases=("default", "secondary"))
def test_05_verify_clean_skip_and_assert_num_queries_on_cold_alias(django_assert_num_queries):
    d = _delta(_SNAP["04"])
    assert d["clean_skipped"] == 1, d  # default was pooled & untouched -> 0 SQL!
    assert d["lazy_skipped"] == 1, d   # secondary was unmaterialized -> 0 SQL!
    assert d["savepoint_reused"] == 0, d

    # First-ever query on cold lazy alias `secondary`: BEGIN + SAVEPOINT must NOT be counted!
    with django_assert_num_queries(1, using="secondary"):
        assert Question.objects.using("secondary").count() == 0

    # Also verify execute_wrapper does not see internal setup SQL.
    seen = []

    def wrapper(execute, sql, params, many, context):
        seen.append(sql)
        return execute(sql, params, many, context)

    with connections["secondary"].execute_wrapper(wrapper):
        Question.objects.using("secondary").create(text="sec-row")
    assert len(seen) == 1 and "INSERT" in seen[0].upper(), seen


@pytest.mark.django_db
def test_06_disallowed_db_blocked_and_nested_atomics(django_capture_on_commit_callbacks):
    # `secondary` is NOT in default databases=("default",), so accessing it must be forbidden.
    with pytest.raises(DatabaseOperationForbidden):
        Question.objects.using("secondary").count()

    # `durable=True` must be allowed inside the pooled testcase atomic.
    with transaction.atomic(durable=True):
        Question.objects.create(text="durable-ok")
    assert Question.objects.filter(text="durable-ok").exists()

    # Nested atomic rollback rolls back inner write AND its on_commit callback.
    fired = []
    with django_capture_on_commit_callbacks(execute=True) as callbacks:
        try:
            with transaction.atomic():
                Question.objects.create(text="rolled-back")
                transaction.on_commit(lambda: fired.append("inner"))
                raise RuntimeError("boom")
        except RuntimeError:
            pass
        transaction.on_commit(lambda: fired.append("outer"))
    assert fired == ["outer"] and len(callbacks) == 1
    assert not Question.objects.filter(text="rolled-back").exists()

    # `atomic(savepoint=False)` error sets needs_rollback; teardown must recover cleanly.
    try:
        with transaction.atomic(savepoint=False):
            raise ValueError("mark-needs-rollback")
    except ValueError:
        pass
    assert connections["default"].needs_rollback is True


@pytest.mark.django_db
def test_07_recovered_after_needs_rollback_and_close_in_tx():
    assert connections["default"].needs_rollback is False
    assert Question.objects.count() == 0
    # Closing a file-based SQLite connection inside atomic sets closed_in_transaction.
    connection.close()
    with pytest.raises(ProgrammingError):
        Question.objects.count()


@pytest.mark.django_db
def test_08_recovered_after_connection_close_and_mirror_no_lock():
    assert connections["default"].closed_in_transaction is False
    Question.objects.create(text="after-close")
    assert Question.objects.count() == 1


@pytest.mark.django_db(databases=("replica",))
def test_09_sqlite_mirror_does_not_lock():
    # Switching to mirror pointing to the same SQLite file drains conflicting idle outer tx.
    assert Question.objects.using("replica").count() == 0
    Question.objects.using("replica").create(text="mirror-write")
    assert Question.objects.using("replica").count() == 1


@pytest.mark.django_db
def test_10_mirror_write_rolled_back():
    assert Question.objects.count() == 0


class TestPooledWithSetUpTestData(TestCase):
    databases = {"default", "secondary"}

    @classmethod
    def setUpTestData(cls):
        cls._snap = get_tx_pool_stats()
        Question.objects.create(text="cls-seed")

    def test_a_writes_default_only(self):
        Question.objects.create(text="from-a")
        self.assertEqual(Question.objects.count(), 2)

    def test_b_reuses_child_savepoint(self):
        self.assertEqual(Question.objects.count(), 1)
        Question.objects.create(text="from-b")
        self.assertEqual(Question.objects.count(), 2)

    def test_c_untouched_skips_sql(self):
        self.assertTrue(connections["default"].in_atomic_block)
        self.assertTrue(connections["secondary"].in_atomic_block)


class TestPooledNoSetUpTestData(TestCase):
    databases = {"default"}

    def test_1(self):
        # Previous TestCase class's setUpTestData was rolled back!
        self.assertEqual(Question.objects.count(), 0)
        Question.objects.create(text="no-setup-1")
        self.assertEqual(Question.objects.count(), 1)

    def test_2(self):
        self.assertEqual(Question.objects.count(), 0)


def test_11_plain_test_sees_not_in_atomic_block():
    assert connections["default"].in_atomic_block is False
    assert connections["default"].atomic_blocks == []


@pytest.mark.django_db
def test_13_time_zone_setting_changed_drains_and_recycles(settings):
    Question.objects.create(text="tz-write")
    settings.TIME_ZONE = "America/New_York"
    assert Question.objects.count() == 1


@pytest.mark.django_db
def test_14_after_tz_override_still_clean(mailoutbox):
    assert Question.objects.count() == 0
    # Verify mailoutbox works cleanly with fast mailbox clearing.
    mail.send_mail("s", "b", "a@example.com", ["c@example.com"])
    assert len(mailoutbox) == 1


def test_15_mailoutbox_cleared(mailoutbox):
    assert mailoutbox == []


@pytest.mark.django_db(transaction=True)
def test_16_transactional_drains_pool_cleanly():
    assert transaction.get_autocommit("default") is True
    Question.objects.create(text="tx-real")
    assert Question.objects.count() == 1


class TestTransactionalAfterPool(TransactionTestCase):
    def test_clean_after_tx(self):
        self.assertEqual(Question.objects.count(), 0)
"#,
    );

    // Run the main test suite!
    let (out, so, se) = run_kyto(d, &py, &["tests/test_tx_pool.py"], &[]);
    assert_native(&out, &so, &se, 0);
    assert!(so.contains("21 passed"), "STDOUT:\n{so}\nSTDERR:\n{se}");

    // Verify that right after a pooled `@pytest.mark.django_db` test (with NO transactional test
    // reordered in between), a plain non-DB test sees `in_atomic_block is False`, AND an external
    // `django_db_blocker.unblock()` drains the idle pooled outer transaction cleanly.
    write(
        d,
        "tests/test_external_unblock_drain.py",
        r#"import pytest
from django.db import connections, transaction
from kyto_worker.django_tx_pool import get_tx_pool_stats, reset_tx_pool_stats
from polls.models import Question


@pytest.mark.django_db
def test_01_populate_idle_pool():
    reset_tx_pool_stats()
    Question.objects.create(text="pooled")
    assert Question.objects.count() == 1


def test_02_plain_sees_not_in_atomic_while_pool_idle():
    assert connections["default"].in_atomic_block is False
    assert connections["default"].atomic_blocks == []


def test_03_external_unblock_drains_idle_pool(django_db_blocker):
    before = get_tx_pool_stats()["pool_drained"]
    with django_db_blocker.unblock():
        assert transaction.get_autocommit("default") is True
        assert Question.objects.count() == 0
    assert get_tx_pool_stats()["pool_drained"] == before + 1
"#,
    );
    let (out_u, so_u, se_u) = run_kyto(d, &py, &["tests/test_external_unblock_drain.py"], &[]);
    assert_native(&out_u, &so_u, &se_u, 0);
    assert!(
        so_u.contains("3 passed"),
        "STDOUT:\n{so_u}\nSTDERR:\n{se_u}"
    );

    // Also test deferred FK constraint failure at teardown + recovery in the next test,
    // AND outer transaction recycling across > MAX_POOL_ROLLBACKS (48) dirty tests.
    write(
        d,
        "tests/test_deferred_and_recycle.py",
        r#"import pytest
from django.db import connection
from kyto_worker.django_tx_pool import MAX_POOL_ROLLBACKS, get_tx_pool_stats, reset_tx_pool_stats
from polls.models import Question


@pytest.mark.django_db
def test_01_broken_deferred_fk_fails_at_teardown():
    with connection.cursor() as cur:
        cur.execute("PRAGMA defer_foreign_keys = ON")
        cur.execute("INSERT INTO polls_choice (label, question_id) VALUES ('orphan', 99999)")


@pytest.mark.django_db
def test_02_next_test_clean_after_constraint_error():
    assert Question.objects.count() == 0
    with connection.cursor() as cur:
        cur.execute("SELECT COUNT(*) FROM polls_choice")
        assert cur.fetchone()[0] == 0
"#,
    );
    let (out2, so2, se2) = run_kyto(d, &py, &["tests/test_deferred_and_recycle.py"], &[]);
    assert_native(&out2, &so2, &se2, 1);
    assert!(
        so2.contains("1 passed") && (so2.contains("1 error") || so2.contains("1 failed")),
        "expected broken deferred FK test to fail/error at teardown and next test to pass.\nSTDOUT:\n{so2}\nSTDERR:\n{se2}"
    );
    assert!(
        so2.contains("IntegrityError") || se2.contains("IntegrityError"),
        "expected IntegrityError for broken deferred FK.\nSTDOUT:\n{so2}\nSTDERR:\n{se2}"
    );

    // Outer transaction recycle test (> MAX_POOL_ROLLBACKS dirty tests).
    write(
        d,
        "tests/test_recycle.py",
        r#"import pytest
from kyto_worker.django_tx_pool import MAX_POOL_ROLLBACKS, get_tx_pool_stats, reset_tx_pool_stats
from polls.models import Question


@pytest.mark.django_db
@pytest.mark.parametrize("i", range(MAX_POOL_ROLLBACKS + 4))
def test_recycle_many(i):
    if i == 0:
        reset_tx_pool_stats()
    assert Question.objects.count() == 0
    Question.objects.create(text=f"row-{i}")


@pytest.mark.django_db
def test_z_verify_recycled():
    stats = get_tx_pool_stats()
    assert stats["pool_recycled"] >= 1, stats
    assert stats["outer_created"] >= 2, stats
    assert stats["savepoint_reused"] >= MAX_POOL_ROLLBACKS - 1, stats
    assert Question.objects.count() == 0
"#,
    );
    let (out3, so3, se3) = run_kyto(d, &py, &["tests/test_recycle.py"], &[]);
    assert_native(&out3, &so3, &se3, 0);
    assert!(so3.contains("53 passed"), "STDOUT:\n{so3}\nSTDERR:\n{se3}");

    // A test whose first query runs inside atomic() on a connection that an earlier
    // transactional test closed. Django's connect() resets atomic_blocks, savepoint_ids and
    // run_on_commit; the lazy lease must put them back. Each file is its own batch on the one
    // worker, so the transactional test (sorted last in its batch) runs right before them.
    write(
        d,
        "tests/test_reconnect_a.py",
        r#"import pytest
from polls.models import Question


@pytest.mark.django_db(transaction=True)
def test_transactional_teardown_closes_connections():
    assert Question.objects.count() == 0
"#,
    );
    write(
        d,
        "tests/test_reconnect_b.py",
        r#"import pytest
from django.db import connection, transaction
from polls.models import Question


@pytest.mark.django_db
def test_first_query_inside_atomic_reconnects():
    calls = []
    with transaction.atomic(savepoint=False):
        transaction.on_commit(lambda: calls.append(1))
        Question.objects.bulk_create([Question(text="a"), Question(text="b")])
    assert Question.objects.count() == 2
    assert calls == []


@pytest.mark.django_db(transaction=True)
def test_transactional_again():
    assert Question.objects.count() == 0
"#,
    );
    write(
        d,
        "tests/test_reconnect_c.py",
        r#"import pytest
from django.db import transaction
from polls.models import Question


@pytest.mark.django_db
def test_nested_savepoint_after_reconnect():
    with transaction.atomic(savepoint=False):
        Question.objects.create(text="outer")
        with transaction.atomic():
            Question.objects.create(text="inner")
    assert Question.objects.count() == 2


@pytest.mark.django_db
def test_next_test_is_clean():
    assert Question.objects.count() == 0
"#,
    );
    let (out4, so4, se4) = run_kyto(
        d,
        &py,
        &[
            "tests/test_reconnect_a.py",
            "tests/test_reconnect_b.py",
            "tests/test_reconnect_c.py",
            "-n",
            "1",
            "--dist",
            "loadfile",
            "-p",
            "no:randomly",
        ],
        &[],
    );
    assert_native(&out4, &so4, &se4, 0);
    assert!(so4.contains("5 passed"), "STDOUT:\n{so4}\nSTDERR:\n{se4}");
}

#[test]
fn django_lazy_atomic_and_pipelined_savepoint_pool_postgres() {
    let Some(py) = find_postgres_django_python() else {
        return;
    };
    let tmp = temp_dir();
    let d = tmp.path();

    let pg_host = std::env::var("PGHOST").unwrap_or_else(|_| "localhost".to_string());
    let pg_port = std::env::var("PGPORT").unwrap_or_else(|_| "5432".to_string());
    let pg_user = std::env::var("PGUSER").unwrap_or_default();
    let pg_pass = std::env::var("PGPASSWORD").unwrap_or_default();

    write(
        d,
        "manage.py",
        "import os\nos.environ.setdefault('DJANGO_SETTINGS_MODULE', 'myproj.settings')\n",
    );
    write(
        d,
        "pytest.ini",
        "[pytest]\nDJANGO_SETTINGS_MODULE = myproj.settings\n",
    );
    write(d, "myproj/__init__.py", "");
    write(
        d,
        "myproj/settings.py",
        &format!(
            r#"SECRET_KEY = "not-a-secret"
DEBUG = True
INSTALLED_APPS = [
    "django.contrib.contenttypes",
    "polls",
]
DATABASES = {{
    "default": {{
        "ENGINE": "django.db.backends.postgresql",
        "NAME": "kyto_pg_tx_pool_default",
        "HOST": {pg_host:?},
        "PORT": {pg_port:?},
        "USER": {pg_user:?},
        "PASSWORD": {pg_pass:?},
    }},
    "secondary": {{
        "ENGINE": "django.db.backends.postgresql",
        "NAME": "kyto_pg_tx_pool_secondary",
        "HOST": {pg_host:?},
        "PORT": {pg_port:?},
        "USER": {pg_user:?},
        "PASSWORD": {pg_pass:?},
    }},
}}
ROOT_URLCONF = "myproj.urls"
USE_TZ = True
DEFAULT_AUTO_FIELD = "django.db.models.AutoField"
"#
        ),
    );
    write(d, "myproj/urls.py", "urlpatterns = []\n");
    write(d, "polls/__init__.py", "");
    write(
        d,
        "polls/models.py",
        r#"from django.db import models


class Question(models.Model):
    text = models.CharField(max_length=200)


class Choice(models.Model):
    question = models.ForeignKey(Question, on_delete=models.CASCADE)
    label = models.CharField(max_length=200)
"#,
    );
    write(d, "polls/migrations/__init__.py", "");
    write(
        d,
        "polls/migrations/0001_initial.py",
        r#"from django.db import migrations, models
import django.db.models.deletion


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
        migrations.CreateModel(
            name="Choice",
            fields=[
                ("id", models.AutoField(primary_key=True, serialize=False)),
                ("label", models.CharField(max_length=200)),
                (
                    "question",
                    models.ForeignKey(
                        on_delete=django.db.models.deletion.CASCADE,
                        to="polls.question",
                    ),
                ),
            ],
        ),
    ]
"#,
    );

    write(
        d,
        "tests/test_pg_tx_pool.py",
        r#"import pytest
from django.db import DatabaseError, connection, connections, transaction
from django.test import TestCase
from kyto_worker.django_tx_pool import get_tx_pool_stats, reset_tx_pool_stats
from polls.models import Choice, Question

_SNAP = {}


def _delta(snap):
    now = get_tx_pool_stats()
    return {k: now[k] - snap[k] for k in now}


@pytest.mark.django_db(databases="__all__")
def test_01_pg_lazy_untouched_secondary(django_assert_num_queries):
    reset_tx_pool_stats()
    _SNAP["01"] = get_tx_pool_stats()
    # First query on `default` must count exactly 1 query (BEGIN + SAVEPOINT hidden).
    with django_assert_num_queries(1):
        assert Question.objects.count() == 0
    q = Question.objects.create(text="pg-1")
    Choice.objects.create(question=q, label="c1")


@pytest.mark.django_db(databases="__all__")
def test_02_pg_pipelined_rollback_and_lazy_secondary():
    d = _delta(_SNAP["01"])
    assert d["outer_created"] == 1, d
    assert d["pipelined_pg_rollbacks"] == 1, d
    assert d["savepoint_reused"] == 1, d
    assert d["lazy_skipped"] == 1, d  # `secondary` never opened or began!
    assert Question.objects.count() == 0
    assert Choice.objects.count() == 0

    _SNAP["02"] = get_tx_pool_stats()
    # Trigger a raw SQL error so Postgres enters TBLOCK_SUBABORT (INERROR) while needs_rollback=False.
    with pytest.raises(DatabaseError):
        with connection.cursor() as cur:
            cur.execute("SELECT 1 / 0")


@pytest.mark.django_db(databases="__all__")
def test_03_pg_recovered_from_inerror():
    d = _delta(_SNAP["02"])
    assert d["outer_created"] == 0, d
    assert d["savepoint_reused"] == 1, d
    # Pipelined constraint check was skipped because tx was INERROR; recovered cleanly!
    assert d["pipelined_pg_rollbacks"] == 0, d
    assert Question.objects.count() == 0
    Question.objects.create(text="after-inerror")
    assert Question.objects.count() == 1


class TestPgPooledClass(TestCase):
    databases = "__all__"

    @classmethod
    def setUpTestData(cls):
        Question.objects.create(text="pg-cls-seed")

    def test_a(self):
        self.assertEqual(Question.objects.count(), 1)
        Question.objects.create(text="pg-a")
        self.assertEqual(Question.objects.count(), 2)

    def test_b(self):
        self.assertEqual(Question.objects.count(), 1)


@pytest.mark.django_db(databases="__all__")
def test_04_pg_after_testcase_class():
    assert Question.objects.count() == 0
    # Outer transaction stayed alive across TestCase class boundary (only 1 outer_created on default!).
    stats = get_tx_pool_stats()
    assert stats["outer_created"] == 1, stats
    assert stats["pipelined_pg_rollbacks"] >= 4, stats


@pytest.mark.django_db(transaction=True)
def test_05_pg_transactional_drains_pool():
    assert transaction.get_autocommit("default") is True
    Question.objects.create(text="pg-tx")
    assert Question.objects.count() == 1
"#,
    );

    // Ensure cleanup of PG test DBs created by standard setup_databases (`test_kyto_pg_tx_pool_*`).
    struct PgCleanup {
        py: String,
    }
    impl Drop for PgCleanup {
        fn drop(&mut self) {
            let dbs = pg_query_kyto_dbs(&self.py, "%kyto_pg_tx_pool_%");
            pg_drop_dbs(&self.py, &dbs);
        }
    }
    let _guard = PgCleanup { py: py.clone() };

    let (out, so, se) = run_kyto(d, &py, &["tests/test_pg_tx_pool.py"], &[]);
    assert_native(&out, &so, &se, 0);
    assert!(so.contains("7 passed"), "STDOUT:\n{so}\nSTDERR:\n{se}");

    // Verify Postgres deferred FK violation is caught by pipelined `SET CONSTRAINTS ALL IMMEDIATE; ROLLBACK TO SAVEPOINT`
    // and that the subsequent test recovers cleanly.
    write(
        d,
        "tests/test_pg_deferred_fk.py",
        r#"import pytest
from django.db import connection
from polls.models import Choice, Question


@pytest.mark.django_db
def test_01_pg_deferred_fk_violation():
    with connection.cursor() as cur:
        cur.execute("SET CONSTRAINTS ALL DEFERRED")
        cur.execute("INSERT INTO polls_choice (label, question_id) VALUES ('bad', 999999)")


@pytest.mark.django_db
def test_02_pg_clean_after_fk_violation():
    assert Question.objects.count() == 0
    assert Choice.objects.count() == 0
    q = Question.objects.create(text="healthy")
    Choice.objects.create(question=q, label="ok")
    assert Choice.objects.count() == 1
"#,
    );
    let (out2, so2, se2) = run_kyto(d, &py, &["tests/test_pg_deferred_fk.py"], &[]);
    assert_native(&out2, &so2, &se2, 1);
    assert!(
        so2.contains("1 passed") && (so2.contains("1 error") || so2.contains("1 failed")),
        "STDOUT:\n{so2}\nSTDERR:\n{se2}"
    );
    assert!(
        so2.contains("IntegrityError") || se2.contains("IntegrityError"),
        "expected IntegrityError on PG deferred FK.\nSTDOUT:\n{so2}\nSTDERR:\n{se2}"
    );

    // A test whose first query runs inside atomic() on a connection that an earlier
    // transactional test closed. Django's connect() resets atomic_blocks, savepoint_ids and
    // run_on_commit; the lazy lease must put them back. Each file is its own batch on the one
    // worker, so the transactional test (sorted last in its batch) runs right before them.
    write(
        d,
        "tests/test_reconnect_a.py",
        r#"import pytest
from polls.models import Question


@pytest.mark.django_db(transaction=True)
def test_transactional_teardown_closes_connections():
    assert Question.objects.count() == 0
"#,
    );
    write(
        d,
        "tests/test_reconnect_b.py",
        r#"import pytest
from django.db import connection, transaction
from polls.models import Question


@pytest.mark.django_db
def test_first_query_inside_atomic_reconnects():
    calls = []
    with transaction.atomic(savepoint=False):
        transaction.on_commit(lambda: calls.append(1))
        Question.objects.bulk_create([Question(text="a"), Question(text="b")])
    assert Question.objects.count() == 2
    assert calls == []


@pytest.mark.django_db(transaction=True)
def test_transactional_again():
    assert Question.objects.count() == 0
"#,
    );
    write(
        d,
        "tests/test_reconnect_c.py",
        r#"import pytest
from django.db import transaction
from polls.models import Question


@pytest.mark.django_db
def test_nested_savepoint_after_reconnect():
    with transaction.atomic(savepoint=False):
        Question.objects.create(text="outer")
        with transaction.atomic():
            Question.objects.create(text="inner")
    assert Question.objects.count() == 2


@pytest.mark.django_db
def test_next_test_is_clean():
    assert Question.objects.count() == 0
"#,
    );
    let (out3, so3, se3) = run_kyto(
        d,
        &py,
        &[
            "tests/test_reconnect_a.py",
            "tests/test_reconnect_b.py",
            "tests/test_reconnect_c.py",
            "-n",
            "1",
            "--dist",
            "loadfile",
            "-p",
            "no:randomly",
        ],
        &[],
    );
    assert_native(&out3, &so3, &se3, 0);
    assert!(so3.contains("5 passed"), "STDOUT:\n{so3}\nSTDERR:\n{se3}");
}

#[test]
fn django_fast_pg_helpers_unlogged_patch_options_merge_and_missing_pg_fallback() {
    let Some(py) = find_django_python() else {
        return;
    };
    let tmp = temp_dir();
    let d = tmp.path();
    write_django_project(d);

    write(
        d,
        "tests/test_fast_pg_unit.py",
        r#"import copy
import pytest
from django.conf import settings
from django.db import connection
from django.db.backends.base.schema import BaseDatabaseSchemaEditor
from kyto_worker.django_fast_pg import (
    apply_fast_pg_database_settings,
    merge_pg_fast_session_options,
    rewrite_create_table_unlogged,
)
from polls.models import Question


def test_merge_pg_fast_session_options():
    assert merge_pg_fast_session_options(None) == "-c synchronous_commit=off -c jit=off"
    assert merge_pg_fast_session_options("") == "-c synchronous_commit=off -c jit=off"
    assert (
        merge_pg_fast_session_options("-c search_path=tenant1")
        == "-c search_path=tenant1 -c synchronous_commit=off -c jit=off"
    )
    # Respects explicit user settings without duplicating or overwriting them.
    assert (
        merge_pg_fast_session_options("-c synchronous_commit=on")
        == "-c synchronous_commit=on -c jit=off"
    )
    assert (
        merge_pg_fast_session_options("-c synchronous_commit=off -c jit=off")
        == "-c synchronous_commit=off -c jit=off"
    )


def test_rewrite_create_table_unlogged_guards():
    assert (
        rewrite_create_table_unlogged("CREATE TABLE %(table)s (%(definition)s)")
        == "CREATE UNLOGGED TABLE %(table)s (%(definition)s)"
    )
    assert (
        rewrite_create_table_unlogged("CREATE TABLE IF NOT EXISTS foo (id int)")
        == "CREATE UNLOGGED TABLE IF NOT EXISTS foo (id int)"
    )
    # Already unlogged / temp / foreign / partitioned tables stay safe.
    assert (
        rewrite_create_table_unlogged("CREATE UNLOGGED TABLE foo (id int)")
        == "CREATE UNLOGGED TABLE foo (id int)"
    )
    assert (
        rewrite_create_table_unlogged("CREATE TEMP TABLE foo (id int)")
        == "CREATE TEMP TABLE foo (id int)"
    )
    assert (
        rewrite_create_table_unlogged("CREATE TEMPORARY TABLE foo (id int)")
        == "CREATE TEMPORARY TABLE foo (id int)"
    )
    assert (
        rewrite_create_table_unlogged("CREATE FOREIGN TABLE foo (id int)")
        == "CREATE FOREIGN TABLE foo (id int)"
    )
    assert (
        rewrite_create_table_unlogged("CREATE TABLE foo (id int) PARTITION BY RANGE (id)")
        == "CREATE TABLE foo (id int) PARTITION BY RANGE (id)"
    )
    # If a custom subclass appended PARTITION BY after sql_create_table was rewritten, UNLOGGED is stripped.
    assert (
        rewrite_create_table_unlogged("CREATE UNLOGGED TABLE foo (id int) PARTITION BY RANGE (id)")
        == "CREATE TABLE foo (id int) PARTITION BY RANGE (id)"
    )


@pytest.mark.django_db(transaction=True)
def test_schema_editor_unlogged_only_for_postgresql_and_custom_subclasses():
    # SQLite must remain regular CREATE TABLE under --fast-db.
    assert connection.vendor == "sqlite"
    with connection.schema_editor(collect_sql=True) as sqlite_editor:
        assert not sqlite_editor.sql_create_table.upper().startswith("CREATE UNLOGGED")
        sql, _ = sqlite_editor.table_sql(Question)
        assert sql.upper().startswith("CREATE TABLE ")
        assert "UNLOGGED" not in sql.upper()

    # Fake PostgreSQL connection verifies BaseDatabaseSchemaEditor + custom subclasses.
    class FakePgConn:
        vendor = "postgresql"
        features = connection.features
        ops = connection.ops

        def __getattr__(self, name):
            return getattr(connection, name)

    pg_conn = FakePgConn()

    class CustomPgEditor(BaseDatabaseSchemaEditor):
        sql_create_table = "CREATE TABLE %(table)s (%(definition)s)"

    class PartitionedPgEditor(BaseDatabaseSchemaEditor):
        def table_sql(self, model):
            sql, params = super().table_sql(model)
            return sql + " PARTITION BY RANGE (id)", params

    ed = BaseDatabaseSchemaEditor(pg_conn, collect_sql=True)
    assert ed.sql_create_table.startswith("CREATE UNLOGGED TABLE ")
    sql, _ = ed.table_sql(Question)
    assert sql.startswith("CREATE UNLOGGED TABLE ")

    custom_ed = CustomPgEditor(pg_conn, collect_sql=True)
    assert custom_ed.sql_create_table.startswith("CREATE UNLOGGED TABLE ")
    custom_sql, _ = custom_ed.table_sql(Question)
    assert custom_sql.startswith("CREATE UNLOGGED TABLE ")

    with PartitionedPgEditor(pg_conn, collect_sql=True) as part_ed:
        part_ed.create_model(Question)
        assert any(
            s.startswith("CREATE TABLE ") and "UNLOGGED" not in s and "PARTITION BY RANGE (id)" in s
            for s in part_ed.collected_sql
        ), part_ed.collected_sql

    # RunSQL-style single CREATE TABLE via execute() is rewritten for PG, but not PARTITION BY / TEMP.
    captured = []
    class FakeCursor:
        def __enter__(self): return self
        def __exit__(self, *a): pass
        def execute(self, sql, params=None): captured.append(sql)
    pg_conn.cursor = lambda: FakeCursor()
    ed_exec = BaseDatabaseSchemaEditor(pg_conn, collect_sql=False, atomic=False)
    ed_exec.execute("CREATE TABLE custom_tbl (id int)")
    ed_exec.execute("CREATE TEMP TABLE tmp_tbl (id int)")
    ed_exec.execute("CREATE TABLE part_tbl (id int) PARTITION BY LIST (id)")
    assert captured == [
        "CREATE UNLOGGED TABLE custom_tbl (id int)",
        "CREATE TEMP TABLE tmp_tbl (id int)",
        "CREATE TABLE part_tbl (id int) PARTITION BY LIST (id)",
    ]


def test_apply_fast_pg_database_settings_external_and_sidecar():
    orig = copy.deepcopy(settings.DATABASES)
    try:
        settings.DATABASES["pg_ext"] = {
            "ENGINE": "django.db.backends.postgresql",
            "NAME": "app",
            "HOST": "db.internal",
            "PORT": "5432",
            "USER": "appuser",
            "PASSWORD": "secret",
            "OPTIONS": {
                "sslmode": "require",
                "connect_timeout": 5,
                "options": "-c search_path=public",
            },
        }
        settings.DATABASES["pg_tenant"] = {
            "ENGINE": "app.postgresql_backend",
            "NAME": "tenants",
            "HOST": "127.0.0.1",
            "PORT": "5432",
            "USER": "tenantuser",
            "PASSWORD": "pw",
            "OPTIONS": {"sslmode": "verify-full", "sslrootcert": "/tmp/ca.pem"},
        }

        # 1. External PG under --fast-db injects synchronous_commit=off and jit=off without touching SQLite.
        apply_fast_pg_database_settings({"fast_db": True}, after_setup=False)
        assert (
            settings.DATABASES["pg_ext"]["OPTIONS"]["options"]
            == "-c search_path=public -c synchronous_commit=off -c jit=off"
        )
        assert settings.DATABASES["pg_ext"]["OPTIONS"]["sslmode"] == "require"
        assert (
            settings.DATABASES["pg_tenant"]["OPTIONS"]["options"]
            == "-c synchronous_commit=off -c jit=off"
        )
        assert "options" not in (settings.DATABASES["default"].get("OPTIONS") or {})

        # 2. Managed sidecar (--fast-pg) redirects PG aliases to Unix socket and strips SSL/TCP options.
        apply_fast_pg_database_settings(
            {
                "fast_db": True,
                "fast_pg": True,
                "fast_pg_socket_dir": "/tmp/kyto-pg-test-sock",
                "fast_pg_port": 5432,
                "fast_pg_user": "postgres",
            },
            after_setup=False,
        )
        for alias in ("pg_ext", "pg_tenant"):
            cfg = settings.DATABASES[alias]
            assert cfg["HOST"] == "/tmp/kyto-pg-test-sock"
            assert cfg["PORT"] == "5432"
            assert cfg["USER"] == "postgres"
            assert cfg["PASSWORD"] == ""
            assert "sslmode" not in (cfg.get("OPTIONS") or {})
            assert "sslrootcert" not in (cfg.get("OPTIONS") or {})
        assert settings.DATABASES["pg_ext"]["OPTIONS"]["connect_timeout"] == 5
        # SQLite alias stays untouched.
        assert settings.DATABASES["default"]["ENGINE"] == "django.db.backends.sqlite3"
    finally:
        settings.DATABASES = orig
"#,
    );

    // 1. Run with `--fast-db` (SQLite project): unit tests + UNLOGGED patch verification pass.
    let (out, so, se) = run_kyto(d, &py, &["--fast-db", "tests/test_fast_pg_unit.py"], &[]);
    assert_native(&out, &so, &se, 0);
    assert!(so.contains("4 passed"), "STDOUT:\n{so}\nSTDERR:\n{se}");

    // 2. `--fast-pg` with missing PG binaries (`KYTO_PG_BIN` pointing at empty dir) warns cleanly
    //    and falls back to the configured database instead of crashing the run.
    let empty_bin = d.join("empty_pg_bin");
    fs::create_dir_all(&empty_bin).unwrap();
    let (out2, so2, se2) = run_kyto(
        d,
        &py,
        &["--fast-pg", "--fast-db", "tests/test_fast_pg_unit.py"],
        &[("KYTO_PG_BIN", empty_bin.as_path())],
    );
    assert_native(&out2, &so2, &se2, 0);
    assert!(so2.contains("4 passed"), "STDOUT:\n{so2}\nSTDERR:\n{se2}");
    assert!(
        se2.contains("kyto: warning: --fast-pg:"),
        "expected fallback warning when PG binaries are absent.\nSTDERR:\n{se2}"
    );
    assert!(
        !so2.contains("fast-pg: unix"),
        "header must not advertise fast-pg when sidecar fell back.\nSTDOUT:\n{so2}"
    );

    // 3. `[tool.kyto] fast_pg = true` in pyproject.toml + `--no-fast-pg` override.
    // Remove `pytest.ini` so `pyproject.toml` is the active config source.
    let _ = fs::remove_file(d.join("pytest.ini"));
    write(
        d,
        "pyproject.toml",
        "[tool.pytest.ini_options]\nDJANGO_SETTINGS_MODULE = \"myproj.settings\"\n\n[tool.kyto]\nfast_pg = true\n",
    );
    let (out3, so3, se3) = run_kyto(
        d,
        &py,
        &["--fast-db", "tests/test_fast_pg_unit.py"],
        &[("KYTO_PG_BIN", empty_bin.as_path())],
    );
    assert_native(&out3, &so3, &se3, 0);
    assert!(
        se3.contains("kyto: warning: --fast-pg:"),
        "expected [tool.kyto] fast_pg=true to activate fast-pg.\nSTDERR:\n{se3}"
    );

    let (out4, so4, se4) = run_kyto(
        d,
        &py,
        &["--fast-db", "--no-fast-pg", "tests/test_fast_pg_unit.py"],
        &[("KYTO_PG_BIN", empty_bin.as_path())],
    );
    assert_native(&out4, &so4, &se4, 0);
    assert!(
        !se4.contains("--fast-pg:"),
        "--no-fast-pg must suppress fast_pg = true from config.\nSTDERR:\n{se4}"
    );
}

#[cfg(unix)]
fn find_django_psycopg_python_and_pg_bin() -> Option<(String, std::path::PathBuf)> {
    let mut candidates: Vec<String> = Vec::new();
    if let Ok(explicit) = std::env::var("KYTO_TEST_PG_PYTHON")
        && !explicit.is_empty()
    {
        candidates.push(explicit);
    }
    candidates.extend(find_pytest_python());
    candidates.extend(["python3", "python"].iter().map(|s| s.to_string()));

    let probe = r#"
import sys
import django
if django.VERSION < (4, 2):
    sys.exit(1)
try:
    import psycopg
except ImportError:
    import psycopg2
"#;
    let py = candidates.into_iter().find(|cand| {
        Command::new(cand)
            .args(["-c", probe])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    })?;

    // Check if local PostgreSQL server binaries (initdb/postgres/pg_ctl) exist on this host.
    let mut search_dirs: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(env_bin) = std::env::var("KYTO_PG_BIN")
        && !env_bin.is_empty()
    {
        search_dirs.push(std::path::PathBuf::from(env_bin));
    }
    if let Some(path_os) = std::env::var_os("PATH") {
        search_dirs.extend(std::env::split_paths(&path_os));
    }
    for parent in [
        "/usr/lib/postgresql",
        "/opt/homebrew/opt",
        "/usr/local/opt",
        "/Library/PostgreSQL",
    ] {
        if let Ok(rd) = fs::read_dir(parent) {
            for entry in rd.flatten() {
                let bin = entry.path().join("bin");
                if bin.is_dir() {
                    search_dirs.push(bin);
                }
            }
        }
    }
    search_dirs.push(std::path::PathBuf::from(
        "/Applications/Postgres.app/Contents/Versions/latest/bin",
    ));

    let pg_bin = search_dirs.into_iter().find(|dir| {
        dir.join("initdb").is_file()
            && dir.join("postgres").is_file()
            && dir.join("pg_ctl").is_file()
    })?;

    Some((py, pg_bin))
}

#[cfg(unix)]
#[test]
fn django_fast_pg_sidecar_spawn_reuse_unlogged_and_external_pg_session_options() {
    let Some((py, pg_bin)) = find_django_psycopg_python_and_pg_bin() else {
        eprintln!("skipping: no Python with Django+psycopg and local PostgreSQL binaries found");
        return;
    };

    // PostgreSQL refuses to run as root (e.g. inside root Docker containers).
    if let Ok(out) = Command::new("id").arg("-u").output()
        && String::from_utf8_lossy(&out.stdout).trim() == "0"
    {
        eprintln!("skipping: cannot start PostgreSQL sidecar as root");
        return;
    }

    let tmp = temp_dir();
    let d = tmp.path();
    write_django_project(d);

    let pg_data_dir = d.join("managed_pg_data");
    let pg_ctl_path = pg_bin.join("pg_ctl");

    struct ManagedPgCleanup {
        pg_ctl: std::path::PathBuf,
        data_dir: std::path::PathBuf,
    }
    impl Drop for ManagedPgCleanup {
        fn drop(&mut self) {
            let sock_dir = fs::read_to_string(self.data_dir.join("kyto-pg.json"))
                .ok()
                .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
                .and_then(|v| {
                    v.get("socket_dir")
                        .and_then(|x| x.as_str())
                        .map(String::from)
                });
            let _ = Command::new(&self.pg_ctl)
                .args(["-D"])
                .arg(&self.data_dir)
                .args(["-m", "immediate", "-w", "-t", "5", "stop"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
            if let Some(sd) = sock_dir
                && sd.starts_with("/tmp/kyto-pg-")
            {
                let _ = fs::remove_dir_all(sd);
            }
        }
    }
    let _pg_cleanup = ManagedPgCleanup {
        pg_ctl: pg_ctl_path.clone(),
        data_dir: pg_data_dir.clone(),
    };

    // Point settings.DATABASES at an unreachable TCP port + SSL require so only `--fast-pg`
    // Unix-socket redirection can make these tests pass.
    write(
        d,
        "myproj/settings.py",
        r#"SECRET_KEY = "not-a-secret"
DEBUG = True
INSTALLED_APPS = [
    "django.contrib.auth", "django.contrib.contenttypes", "django.contrib.sessions",
    "django.contrib.messages", "django.contrib.admin", "polls",
]
DATABASES = {
    "default": {
        "ENGINE": "django.db.backends.postgresql",
        "NAME": "kyto_fast_pg_default",
        "HOST": "127.0.0.1",
        "PORT": "1",
        "USER": "unreachable_user",
        "PASSWORD": "unreachable_password",
        "OPTIONS": {"sslmode": "require"},
    },
    "logs": {
        "ENGINE": "django.db.backends.postgresql",
        "NAME": "kyto_fast_pg_logs",
        "HOST": "127.0.0.1",
        "PORT": "1",
        "USER": "unreachable_user",
        "PASSWORD": "unreachable_password",
        "OPTIONS": {"sslmode": "verify-full"},
    },
}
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

    let counter_file = d.join("migration_runs.log");
    write(
        d,
        "polls/migrations/0001_initial.py",
        r#"import pathlib
from django.db import migrations, models


def _record_run(apps, schema_editor):
    if schema_editor.connection.alias == "default":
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
        migrations.RunSQL(
            "CREATE TABLE polls_custom_raw (id serial PRIMARY KEY, label text)",
            reverse_sql="DROP TABLE IF EXISTS polls_custom_raw",
        ),
        migrations.RunSQL(
            "CREATE TABLE polls_part_events (id int) PARTITION BY RANGE (id)",
            reverse_sql="DROP TABLE IF EXISTS polls_part_events",
        ),
        migrations.RunPython(_record_run, migrations.RunPython.noop),
    ]
"#,
    );

    write(
        d,
        "tests/test_fast_pg_live.py",
        r#"import os
import pytest
from django.db import connection, connections
from polls.models import Question


@pytest.mark.django_db(databases="__all__")
def test_sidecar_unix_socket_tuning_and_unlogged_tables():
    # Connected over Unix domain socket, not TCP.
    sock_dir = os.environ.get("KYTO_FAST_PG_SOCKET", "")
    assert sock_dir.startswith("/"), f"expected Unix socket dir, got {sock_dir!r}"
    assert connection.settings_dict["HOST"] == sock_dir
    assert connections["logs"].settings_dict["HOST"] == sock_dir

    with connection.cursor() as cur:
        for param, expected in (
            ("fsync", "off"),
            ("synchronous_commit", "off"),
            ("full_page_writes", "off"),
            ("jit", "off"),
            ("autovacuum", "off"),
            ("track_activities", "off"),
            ("track_counts", "off"),
        ):
            cur.execute(f"SHOW {param}")
            assert cur.fetchone()[0] == expected, f"SHOW {param}"

        # Tables created under --fast-db must be UNLOGGED ('u'), including RunSQL tables.
        # Partitioned table remains 'p' (PostgreSQL forbids UNLOGGED partitioned tables).
        cur.execute(
            "SELECT relname, relpersistence FROM pg_class "
            "WHERE relname IN ('polls_question', 'django_migrations', 'polls_custom_raw', 'polls_part_events')"
        )
        pers = dict(cur.fetchall())
        assert pers["polls_question"] == "u", pers
        assert pers["django_migrations"] == "u", pers
        assert pers["polls_custom_raw"] == "u", pers
        assert pers["polls_part_events"] == "p", pers

    # RunSQL-style table referencing an UNLOGGED Django model via FK succeeds without PG 42P16 error.
    with connection.schema_editor() as editor:
        editor.execute(
            "CREATE TABLE polls_fk_child (id serial PRIMARY KEY, question_id int REFERENCES polls_question(id))"
        )
    with connection.cursor() as cur:
        cur.execute("SELECT relpersistence FROM pg_class WHERE relname = 'polls_fk_child'")
        assert cur.fetchone() == ("u",)

    # Both default and logs aliases work against the sidecar.
    q = Question.objects.create(text="sidecar-ok")
    assert Question.objects.filter(pk=q.pk).count() == 1
    with connections["logs"].cursor() as cur:
        cur.execute("SELECT 1")
        assert cur.fetchone() == (1,)


@pytest.mark.django_db(transaction=True)
def test_dynamic_tenant_schema_tables_are_unlogged():
    # Simulates django-tenants dynamic schema creation + schema_editor table creation.
    with connection.cursor() as cur:
        cur.execute("CREATE SCHEMA tenant_alpha")
        cur.execute("SET search_path TO tenant_alpha, public")
    try:
        with connection.schema_editor() as editor:
            editor.create_model(Question)
        with connection.cursor() as cur:
            cur.execute(
                "SELECT c.relpersistence FROM pg_class c "
                "JOIN pg_namespace n ON n.oid = c.relnamespace "
                "WHERE n.nspname = 'tenant_alpha' AND c.relname = 'polls_question'"
            )
            assert cur.fetchone() == ("u",)
    finally:
        with connection.cursor() as cur:
            cur.execute("SET search_path TO public")
            cur.execute("DROP SCHEMA IF EXISTS tenant_alpha CASCADE")
"#,
    );

    let env_fast_pg = [("KYTO_FAST_PG_DIR", pg_data_dir.as_path())];

    // 1. Cold run: spawns managed sidecar, runs migrations once across -n 2, clones via FILE_COPY.
    let (out1, so1, se1) = run_kyto(
        d,
        &py,
        &[
            "-n",
            "2",
            "--fast-pg",
            "--fast-db",
            "tests/test_fast_pg_live.py",
        ],
        &env_fast_pg,
    );
    assert_native(&out1, &so1, &se1, 0);
    assert!(so1.contains("2 passed"), "STDOUT:\n{so1}\nSTDERR:\n{se1}");
    assert!(so1.contains("fast-pg: unix"), "STDOUT:\n{so1}");
    assert!(so1.contains("fast-db:"), "STDOUT:\n{so1}");
    assert_eq!(
        read_nonempty_lines(&counter_file).len(),
        1,
        "cold --fast-pg --fast-db run must migrate once across -n 2"
    );

    let pid1 = fs::read_to_string(pg_data_dir.join("postmaster.pid"))
        .expect("postmaster.pid missing")
        .lines()
        .next()
        .unwrap()
        .trim()
        .to_string();

    // 2. Warm run: reuses the exact same running sidecar PID AND warm --fast-db DBs (0 migrations).
    let (out2, so2, se2) = run_kyto(
        d,
        &py,
        &[
            "-n",
            "2",
            "--fast-pg",
            "--fast-db",
            "tests/test_fast_pg_live.py",
        ],
        &env_fast_pg,
    );
    assert_native(&out2, &so2, &se2, 0);
    assert!(so2.contains("2 passed"), "STDOUT:\n{so2}\nSTDERR:\n{se2}");
    let pid2 = fs::read_to_string(pg_data_dir.join("postmaster.pid"))
        .expect("postmaster.pid missing on run 2")
        .lines()
        .next()
        .unwrap()
        .trim()
        .to_string();
    assert_eq!(
        pid1, pid2,
        "second run must reuse the running fast-pg postmaster"
    );
    assert_eq!(
        read_nonempty_lines(&counter_file).len(),
        1,
        "warm --fast-pg --fast-db run must run 0 migrations"
    );

    // 3. `--fast-pg` WITHOUT `--fast-db`: reuses sidecar, tables stay regular logged ('p').
    write(
        d,
        "tests/test_fast_pg_only.py",
        r#"import pytest
from django.db import connection


@pytest.mark.django_db
def test_without_fast_db_tables_remain_logged():
    with connection.cursor() as cur:
        cur.execute("SELECT relpersistence FROM pg_class WHERE relname = 'polls_question'")
        assert cur.fetchone() == ("p",)
"#,
    );
    let (out3, so3, se3) = run_kyto(
        d,
        &py,
        &["--fast-pg", "tests/test_fast_pg_only.py"],
        &env_fast_pg,
    );
    assert_native(&out3, &so3, &se3, 0);
    assert!(so3.contains("1 passed"), "STDOUT:\n{so3}\nSTDERR:\n{se3}");
    assert!(so3.contains("fast-pg: unix"), "STDOUT:\n{so3}");
    assert!(!so3.contains("fast-db:"), "STDOUT:\n{so3}");

    // 4. External PostgreSQL under `--fast-db` (WITHOUT `--fast-pg`):
    //    Start a separate plain Postgres instance with `synchronous_commit=on` and `jit=on`
    //    and verify `--fast-db` injects per-session `-c synchronous_commit=off -c jit=off`
    //    while preserving existing `-c application_name=...` and creating UNLOGGED tables.
    let ext_pg_dir = d.join("ext_pg_data");
    let ext_sock_dir =
        std::path::PathBuf::from(format!("/tmp/kyto-extpg-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&ext_sock_dir);
    fs::create_dir_all(&ext_sock_dir).unwrap();

    struct ExtPgCleanup {
        pg_ctl: std::path::PathBuf,
        data_dir: std::path::PathBuf,
        sock_dir: std::path::PathBuf,
    }
    impl Drop for ExtPgCleanup {
        fn drop(&mut self) {
            let _ = Command::new(&self.pg_ctl)
                .args(["-D"])
                .arg(&self.data_dir)
                .args(["-m", "immediate", "-w", "-t", "5", "stop"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
            let _ = fs::remove_dir_all(&self.sock_dir);
        }
    }
    let _ext_cleanup = ExtPgCleanup {
        pg_ctl: pg_ctl_path.clone(),
        data_dir: ext_pg_dir.clone(),
        sock_dir: ext_sock_dir.clone(),
    };

    let init_ok = Command::new(pg_bin.join("initdb"))
        .args(["-D"])
        .arg(&ext_pg_dir)
        .args([
            "-U",
            "postgres",
            "--auth=trust",
            "--no-sync",
            "--encoding=UTF8",
            "--no-locale",
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    assert!(init_ok, "failed to init temporary external PG");

    let ext_sock_str = ext_sock_dir.to_string_lossy().to_string();
    fs::write(
        ext_pg_dir.join("postgresql.auto.conf"),
        format!(
            "listen_addresses = ''\n\
             unix_socket_directories = '{}'\n\
             port = 5432\n\
             synchronous_commit = on\n\
             jit = on\n",
            ext_sock_str.replace('\'', "''")
        ),
    )
    .unwrap();
    let start_ok = Command::new(&pg_ctl_path)
        .args(["-D"])
        .arg(&ext_pg_dir)
        .args(["-l"])
        .arg(ext_pg_dir.join("pg.log"))
        .args(["-w", "-t", "15", "start"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    assert!(start_ok, "failed to start temporary external PG");

    write(
        d,
        "myproj/settings_ext.py",
        &format!(
            r#"from myproj.settings import *
DATABASES = {{
    "default": {{
        "ENGINE": "django.db.backends.postgresql",
        "NAME": "kyto_ext_pg_db",
        "HOST": {ext_sock_str:?},
        "PORT": "5432",
        "USER": "postgres",
        "PASSWORD": "",
        "OPTIONS": {{"options": "-c application_name=kyto_ext_app"}},
    }},
}}
"#
        ),
    );
    write(
        d,
        "tests/test_ext_pg_fast_db.py",
        r#"import pytest
from django.db import connection


@pytest.mark.django_db
def test_external_pg_fast_db_session_options_and_unlogged():
    with connection.cursor() as cur:
        cur.execute("SHOW synchronous_commit")
        assert cur.fetchone() == ("off",)
        cur.execute("SHOW jit")
        assert cur.fetchone() == ("off",)
        cur.execute("SHOW application_name")
        assert cur.fetchone() == ("kyto_ext_app",)
        cur.execute("SELECT relpersistence FROM pg_class WHERE relname = 'polls_question'")
        assert cur.fetchone() == ("u",)
"#,
    );

    let (out4, so4, se4) = run_kyto(
        d,
        &py,
        &[
            "--ds=myproj.settings_ext",
            "--fast-db",
            "tests/test_ext_pg_fast_db.py",
        ],
        &[],
    );
    assert_native(&out4, &so4, &se4, 0);
    assert!(so4.contains("1 passed"), "STDOUT:\n{so4}\nSTDERR:\n{se4}");
    assert!(so4.contains("fast-db:"), "STDOUT:\n{so4}");
    assert!(!so4.contains("fast-pg:"), "STDOUT:\n{so4}");
}
