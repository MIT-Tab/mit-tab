.PHONY: all production web test tests django-test shell clean

export DJANGO_SETTINGS_MODULE := mittab.settings

all: production

production:
	@true

# The Rust server on 127.0.0.1:8001, with webpack watching assets.
web:
	./bin/dev-server

tests: test

# The Rust workspace tests that CI's lint job runs.
test:
	cargo test --locked --workspace --all-targets --manifest-path rust/Cargo.toml

# The Django reference app, used as the parity oracle.
django-test:
	uv run ./bin/setup password
	uv run pytest --reuse-db mittab/

shell:
	uv run python manage.py shell

clean:
	find . -name '*.pyc' -delete
	find . -name '__pycache__' -delete
