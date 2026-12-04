//! Model columns of application types stored as another column type with `#[derive(Cast)]`: an
//! enum stored as an integer code, and a struct stored as text, through the database, form fields,
//! and route parameters.

use crate::support::on_each_database;
use laravel::Application;
use laravel::config::database::ConnectionConfig;
use laravel::db::{self, col};
use laravel::model::{create, model, update};
use laravel::prelude::{Params, Router, route};
use laravel::testing::prelude::*;
use laravel::validation::Valid;
use serde::{Deserialize, Serialize};
use serde_json::json;

/// An enum stored as an integer code instead of its name. Serde reads and writes it as its code
/// too, so a form field and a route parameter take the code.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, laravel::Cast)]
#[serde(try_from = "i32", into = "i32")]
#[cast(i32)]
pub enum Priority {
    Low,
    Normal,
    Urgent,
}

impl TryFrom<i32> for Priority {
    type Error = laravel::Error;

    fn try_from(code: i32) -> laravel::Result<Self> {
        match code {
            1 => Ok(Self::Low),
            2 => Ok(Self::Normal),
            3 => Ok(Self::Urgent),
            _ => Err(laravel::Error::msg(format!("{code} is not a priority"))),
        }
    }
}

impl From<&Priority> for i32 {
    fn from(priority: &Priority) -> Self {
        match priority {
            Priority::Low => 1,
            Priority::Normal => 2,
            Priority::Urgent => 3,
        }
    }
}

impl From<Priority> for i32 {
    fn from(priority: Priority) -> Self {
        Self::from(&priority)
    }
}

/// A struct with several fields stored as one text value, with an error type of its own. Serde
/// reads and writes it as that text.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, laravel::Cast)]
#[serde(try_from = "String", into = "String")]
#[cast(String)]
pub struct EmailAddress {
    pub local: String,
    pub domain: String,
}

#[derive(Debug)]
pub struct InvalidEmailAddress(String);

impl std::fmt::Display for InvalidEmailAddress {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{:?} is not an email address", self.0)
    }
}

impl std::error::Error for InvalidEmailAddress {}

impl TryFrom<String> for EmailAddress {
    type Error = InvalidEmailAddress;

    fn try_from(address: String) -> Result<Self, Self::Error> {
        match address.split_once('@') {
            Some((local, domain)) if !local.is_empty() && !domain.is_empty() => Ok(Self {
                local: local.into(),
                domain: domain.into(),
            }),
            _ => Err(InvalidEmailAddress(address)),
        }
    }
}

impl From<&EmailAddress> for String {
    fn from(address: &EmailAddress) -> Self {
        format!("{}@{}", address.local, address.domain)
    }
}

impl From<EmailAddress> for String {
    fn from(address: EmailAddress) -> Self {
        Self::from(&address)
    }
}

#[model]
pub struct Task {
    pub id: i64,
    pub title: String,
    pub priority: Priority,
    pub owner: EmailAddress,
    pub reviewer: Option<EmailAddress>,
}

// `with_max` and `with_min` take a type stored as a number that implements `Serialize` and
// `Deserialize`.
const _: fn() = || {
    fn ordered<T: laravel::model::Ordered<Value = Priority>>() {}
    ordered::<Priority>();
    ordered::<Option<Priority>>();
};

fn app(connection: ConnectionConfig) -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_config(move |config, _| {
            config.database.default = "app".into();
            config.database.add_connection("app", connection);
        })
        .with_routing(|routing, _| {
            routing.routes(|route: &mut Router| {
                route.post("/tasks", store_task);
                route.get("/tasks/priority/{priority}", tasks_by_priority);
            });
        })
        .create()
}

async fn create_table() -> laravel::Result<()> {
    db::default_connection()?
        .schema()
        .create("tasks", |table| {
            table.id();
            table.string("title");
            table.integer("priority");
            table.string("owner");
            table.string("reviewer").nullable();
        })
        .await
}

fn email(address: &str) -> EmailAddress {
    EmailAddress::try_from(address.to_owned()).unwrap()
}

async fn cast_columns_read_write_and_filter(app: Application) -> laravel::Result<()> {
    app.scope(async || -> laravel::Result<()> {
        create_table().await?;

        let taylor = email("taylor@laravel.com");
        let jess = email("jess@example.com");

        let mut deploy = create!(Task {
            title: "Deploy",
            priority: Priority::Urgent,
            owner: taylor.clone(),
            reviewer: None
        })
        .await?;
        create!(Task {
            title: "Docs",
            priority: Priority::Low,
            owner: jess.clone(),
            reviewer: Some(taylor.clone())
        })
        .await?;

        // Written through `From<&T>` for the stored type, NULL for `None`.
        let stored = db::table("tasks").filter(col("title").eq("Deploy"));
        assert_eq!(stored.value::<i32>("priority").await?, Some(3));
        assert_eq!(
            stored.value::<String>("owner").await?.as_deref(),
            Some("taylor@laravel.com")
        );
        assert_eq!(stored.value::<String>("reviewer").await?, None);

        // Read through `TryFrom` the stored type.
        let found = Task::find_or_fail(deploy.id).await?;
        assert_eq!(
            (found.priority, &found.owner, &found.reviewer),
            (Priority::Urgent, &taylor, &None)
        );

        // Typed filters take the type, owned or borrowed, and in lists and `Option` columns.
        let titles: Vec<String> = Task::query()
            .filter(Task::priority.eq(Priority::Urgent))
            .pluck(Task::title)
            .await?;
        assert_eq!(titles, vec!["Deploy"]);
        let titles: Vec<String> = Task::query().filter(Task::owner.ne(&taylor)).pluck(Task::title).await?;
        assert_eq!(titles, vec!["Docs"]);
        let titles: Vec<String> = Task::query()
            .filter(Task::priority.is_in([Priority::Low, Priority::Urgent]))
            .pluck(Task::title)
            .await?;
        assert_eq!(titles.len(), 2);
        let titles: Vec<String> = Task::query()
            .filter(Task::reviewer.eq(Some(taylor.clone())))
            .pluck(Task::title)
            .await?;
        assert_eq!(titles, vec!["Docs"]);

        // Comparisons follow the stored values: Urgent (3) is greater than Normal (2).
        let titles: Vec<String> = Task::query()
            .filter(Task::priority.ge(Priority::Normal))
            .pluck(Task::title)
            .await?;
        assert_eq!(titles, vec!["Deploy"]);

        // A type stored as text gets the text filters, matching the stored text.
        let titles: Vec<String> = Task::query()
            .filter(Task::owner.ends_with("@laravel.com"))
            .pluck(Task::title)
            .await?;
        assert_eq!(titles, vec!["Deploy"]);

        // `update!` and the update builder's setters.
        update!(deploy {
            reviewer: Some(jess.clone())
        })
        .await?;
        deploy.update().priority(Priority::Normal).await?;
        let found = Task::find_or_fail(deploy.id).await?;
        assert_eq!(
            (found.priority, &found.reviewer),
            (Priority::Normal, &Some(jess.clone()))
        );

        // Raw queries bind and decode the type too.
        let owner = &jess;
        let row = db::query!("SELECT owner, priority FROM tasks WHERE owner = {owner}")
            .select_one()
            .await?
            .expect("a task owned by jess");
        assert_eq!(row.try_get::<EmailAddress>("owner")?, jess);
        assert_eq!(row.try_get::<Priority>("priority")?, Priority::Low);

        // Serialization uses the type's own `Serialize`, here the stored value.
        let json = serde_json::to_value(&found)?;
        assert_eq!(json["priority"], json!(2));
        assert_eq!(json["owner"], json!("taylor@laravel.com"));

        // A stored value `TryFrom` rejects fails the read with the conversion's error.
        db::query!("INSERT INTO tasks (title, priority, owner) VALUES ('Unknown priority', 9, 'jess@example.com')")
            .insert()
            .await?;
        db::query!("INSERT INTO tasks (title, priority, owner) VALUES ('No owner', 1, 'nobody')")
            .insert()
            .await?;
        let error = Task::query()
            .filter(Task::title.eq("Unknown priority"))
            .first()
            .await
            .expect_err("9 isn't a priority");
        assert!(format!("{error:#}").contains("9 is not a priority"), "{error:#}");
        let error = Task::query()
            .filter(Task::title.eq("No owner"))
            .first()
            .await
            .expect_err("nobody isn't an email address");
        assert!(
            format!("{error:#}").contains("\"nobody\" is not an email address"),
            "{error:#}"
        );

        Ok(())
    })
    .await
}

#[laravel::input(fills = Task)]
#[validate(anyone)]
pub struct NewTask {
    pub title: String,
    #[validate(min_value(2))]
    pub priority: Priority,
    #[validate(unique(Task::owner), ends_with("@laravel.com"))]
    pub owner: EmailAddress,
    pub reviewer: Option<EmailAddress>,
}

async fn store_task(Valid(input): Valid<NewTask>) -> laravel::Result<laravel::http::Json<Task>> {
    Ok(laravel::http::Json(Task::create().fill(input).await?))
}

async fn tasks_by_priority(Params(priority): Params<Priority>) -> laravel::Result<String> {
    let titles: Vec<String> = Task::query()
        .filter(Task::priority.eq(priority))
        .pluck(Task::title)
        .await?;
    Ok(titles.join(","))
}

async fn cast_types_are_form_fields_and_route_parameters(app: Application) -> laravel::Result<()> {
    app.scope(async || -> laravel::Result<()> {
        create_table().await?;

        // A route parameter is written as the stored value.
        assert_eq!(
            route!(tasks_by_priority, Priority::Urgent)?,
            "http://localhost/tasks/priority/3"
        );

        Ok(())
    })
    .await?;

    let task = |priority: serde_json::Value, owner: &str| json!({ "title": "Deploy", "priority": priority, "owner": owner, "reviewer": null });

    // The field reads through `TryFrom`, fills the model, and rules see the stored value.
    app.post("/tasks")
        .json(task(json!(3), "taylor@laravel.com"))
        .await
        .assert_ok()
        .assert_json_path("priority", 3)
        .assert_json_path("owner", "taylor@laravel.com");
    app.post("/tasks")
        .json(task(json!(3), "taylor@laravel.com"))
        .await
        .assert_unprocessable()
        .assert_json_path("errors", json!({ "owner": ["The owner has already been taken."] }));
    app.post("/tasks")
        .json(task(json!(1), "abigail@laravel.com"))
        .await
        .assert_unprocessable()
        .assert_json_path(
            "errors",
            json!({ "priority": ["The priority field must be at least 2."] }),
        );
    app.post("/tasks")
        .json(task(json!(2), "jess@example.com"))
        .await
        .assert_unprocessable()
        .assert_json_path(
            "errors",
            json!({ "owner": ["The owner field must end with one of the following: @laravel.com."] }),
        );

    // An input `TryFrom` rejects fails validation for its field.
    app.post("/tasks")
        .json(task(json!(9), "abigail@laravel.com"))
        .await
        .assert_unprocessable()
        .assert_json_path("errors", json!({ "priority": ["The priority field is invalid."] }));
    app.post("/tasks")
        .json(task(json!(2), "nobody"))
        .await
        .assert_unprocessable()
        .assert_json_path("errors", json!({ "owner": ["The owner field is invalid."] }));

    // A route parameter reads the stored value through `TryFrom`; one it rejects is a 404.
    app.get("/tasks/priority/3").await.assert_ok().assert_see("Deploy");
    app.get("/tasks/priority/1").await.assert_ok().assert_dont_see("Deploy");
    app.get("/tasks/priority/9").await.assert_not_found();

    Ok(())
}

on_each_database! {
    cast_columns_read_write_and_filter => "laravel_cast_columns",
    cast_types_are_form_fields_and_route_parameters => "laravel_cast_requests",
}
