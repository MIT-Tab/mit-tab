# Contributing to MIT-Tab

Thank you for your interest in contributing to MIT-Tab! This document provides guidelines and information for developers looking to contribute to the project.

## Table of Contents

- [Code of Conduct](#code-of-conduct)
- [Getting Started](#getting-started)
- [Development Setup](#development-setup)
- [Development Guidelines](#development-guidelines)
- [Submitting Changes](#submitting-changes)
- [Getting Help](#getting-help)

## Code of Conduct

We are committed to providing a welcoming and inclusive environment for all contributors. Please be respectful and professional in all interactions.

## Getting Started

MIT-Tab is a web application written in Rust and used to manage APDA debate tournaments. The original Django app under `mittab/` is kept as the reference for parity tests. Before contributing:

1. Familiarize yourself with [the user documentation](https://mit-tab.readthedocs.io/en/latest/) to understand how the application works
2. Set up your development environment following the [Development Setup](#development-setup) guide below
3. Check the [issues page](https://github.com/MIT-Tab/mit-tab/issues) for tasks that need help

## Codex and Claude Code workflows

The shared [`mittab-task` skill](.agents/skills/mittab-task/SKILL.md) and its helpers
are committed to the repo. Codex discovers `.agents/skills/mittab-task`; Claude Code
discovers the relative symlink at `.claude/skills/mittab-task`. `AGENTS.md` requires
the workflow, and `CLAUDE.md` imports those same instructions. No copying to a home
directory or machine-specific skill installation is needed. Start a new agent
session after pulling these files. Clones/worktrees need Git symlink support
(Windows: use WSL).

If you have an old user-level `mittab-task` skill, remove or rename it so it cannot
shadow the repo version. Keep shared changes in `.agents/skills/mittab-task`.
The scripts derive paths from the checkout; development dependencies, MySQL and
`.env` still need the platform setup below. See the skill for worktree, screenshot,
and CI commands, including the different background notification modes for Codex
and Claude. Never manually poll CI from the agent.

Discovery references: [Codex skills](https://developers.openai.com/codex/skills/),
[Claude Code skills](https://code.claude.com/docs/en/skills), and
[Claude instruction imports](https://code.claude.com/docs/en/memory#import-additional-files).

## Development Setup

This guide will help you set up a local development environment for MIT-Tab. The setup process varies by operating system - expand the section for your platform below.

### Prerequisites

Install Rust with rustup for the native server. `rust-toolchain.toml` pins Rust 1.100.0, and rustup installs it on first use. Python and uv run the reference tests.

Before you begin, ensure you have:
- Git installed
- A text editor or IDE
- Basic familiarity with terminal/command line

### Platform-Specific Setup

<details>
<summary><b> macOS Setup</b></summary>

#### Step 1: Install Homebrew

If you don't already have a package manager, Homebrew is recommended for macOS. See [https://brew.sh/](https://brew.sh/) for installation instructions.

#### Step 2: Clone the Repository

```bash
git clone https://github.com/MIT-Tab/mit-tab.git
cd mit-tab
```

Open the `mit-tab` directory in your IDE.

#### Step 3: Install and Configure MySQL

Install MySQL using Homebrew:

```bash
brew install mysql
brew services start mysql
mysql_secure_installation
```

The `mysql_secure_installation` command will prompt you to set a root password and configure security settings.

Log into MySQL and create the database:

```bash
mysql -u root -p
```

Run these SQL commands to create the database and user for the application:

```sql
CREATE DATABASE mittab;
CREATE USER 'mittab'@'localhost' IDENTIFIED BY 'your_password';
GRANT ALL PRIVILEGES ON *.* TO 'mittab'@'localhost';
FLUSH PRIVILEGES;
\quit;
```

#### Step 4: Configure Environment Variables

Copy the example environment file and update it with your MySQL credentials:

```bash
cp .env.example .env
```

Edit `.env` and update the MySQL settings to match what you set in Step 3.

#### Step 5: Install Node.js

Install NVM (Node Version Manager) to manage Node.js versions. This allows you to easily switch between Node versions for different projects. Installation instructions are available at the [NVM repository](https://github.com/nvm-sh/nvm).

Once NVM is installed, use it to install Node.js. The project may specify a required version in `.nvmrc`:

```bash
nvm install
nvm use
```

If there's no `.nvmrc` file, check `package.json` for the required Node version.

#### Step 6: Install UV and Python Dependencies

Install UV, which manages the project Python version and Python dependencies:

```bash
curl -LsSf https://astral.sh/uv/install.sh | sh
export PATH="$HOME/.local/bin:$PATH"
uv sync --all-groups
```

#### Step 7: Install JavaScript Dependencies

```bash
npm install
```

#### Step 8: Initialize the Database

Build the Rust server and load the development fixture into an empty database:

```bash
set -a
. ./.env
set +a
cargo build --locked --manifest-path rust/Cargo.toml -p mittab-server
TAB_PASSWORD=password TOURNAMENT_NAME=local-test ./rust/target/debug/mittab-server init
```

#### Step 9: Start the Development Server

```bash
./bin/dev-server
```

The application should now be running at `http://127.0.0.1:8001`

Default login credentials:
- **Username**: `tab`
- **Password**: `password`

</details>

<details>
<summary><b> Windows Setup (WSL)</b></summary>

#### Step 1: Install WSL

It is strongly recommended to use Windows Subsystem for Linux (WSL) for development on Windows. Install it by running this command in PowerShell or Command Prompt:

```bash
wsl --install
```

This will install Ubuntu by default. Once installed, create a username and password when prompted.

#### Step 2: Connect Your IDE to WSL

If using VS Code, install the "Remote - WSL" extension, then click the blue button in the bottom-left corner, select **WSL**, choose **Ubuntu**, and follow the prompts. This allows you to develop directly in the Linux environment.

#### Step 3: Continue with Linux Setup

Now that you have a Linux environment through WSL, follow the **Linux Setup (Debian/Ubuntu)** instructions below.

</details>

<details>
<summary><b> Linux Setup (Debian/Ubuntu)</b></summary>

#### Step 1: Clone the Repository

```bash
git clone https://github.com/MIT-Tab/mit-tab.git
cd mit-tab
```

Open the `mit-tab` directory in your IDE.

#### Step 2: Install and Configure MySQL

Update your package list and install MySQL:

```bash
sudo apt update
sudo apt install mysql-server libmysqlclient-dev
```

The `libmysqlclient-dev` package is needed to build the Python MySQL client.

Log into MySQL and create the database:

```bash
sudo mysql -u root -p
```

Run these SQL commands to create the database and user for the application:

```sql
CREATE DATABASE mittab;
CREATE USER 'mittab'@'localhost' IDENTIFIED BY 'your_password';
GRANT ALL PRIVILEGES ON *.* TO 'mittab'@'localhost';
FLUSH PRIVILEGES;
\quit;
```

#### Step 3: Configure Environment Variables

Copy the example environment file and update it with your MySQL credentials:

```bash
cp .env.example .env
```

Edit `.env` and update the MySQL settings to match what you set in Step 2.

#### Step 4: Install Node.js

Install NVM (Node Version Manager) to manage Node.js versions. This allows you to easily switch between Node versions for different projects. Installation instructions are available at the [NVM repository](https://github.com/nvm-sh/nvm).

Once NVM is installed, use it to install Node.js. The project may specify a required version in `.nvmrc`:

```bash
nvm install
nvm use
```

If there's no `.nvmrc` file, check `package.json` for the required Node version.

#### Step 5: Install UV and Python Dependencies

First, install dependencies needed to build Python packages:

```bash
sudo apt-get install libffi-dev libmysqlclient-dev curl
```

Install UV, which manages the project Python version and Python dependencies:

```bash
curl -LsSf https://astral.sh/uv/install.sh | sh
export PATH="$HOME/.local/bin:$PATH"
uv sync --all-groups
```

#### Step 6: Install JavaScript Dependencies

```bash
npm install
```

#### Step 7: Initialize the Database

Build the Rust server and load the development fixture into an empty database:

```bash
set -a
. ./.env
set +a
cargo build --locked --manifest-path rust/Cargo.toml -p mittab-server
TAB_PASSWORD=password TOURNAMENT_NAME=local-test ./rust/target/debug/mittab-server init
```

#### Step 8: Start the Development Server

```bash
./bin/dev-server
```

The application should now be running at `http://127.0.0.1:8001`

Default login credentials:
- **Username**: `tab`
- **Password**: `password`

</details>

### Alternative: Docker Setup

Build the Rust application image with `docker build -t mittab:dev .`. Run it with the MySQL connection settings described in the README. The image includes the web assets and `mysqldump`. For a fresh database, set `TAB_PASSWORD` through the container environment.

## Development Guidelines

### Code Quality

#### Linting and Formatting

Before submitting a PR, run the Rust, Python reference, and asset checks.

```bash
cargo fmt --manifest-path rust/Cargo.toml --all --check
cargo clippy --locked --manifest-path rust/Cargo.toml --workspace --all-targets -- -D warnings
cargo test --locked --manifest-path rust/Cargo.toml --workspace --all-targets
uv run python bin/check-dependency-age
uv run pylint mittab
npm run lint
```

The CI pipeline runs these checks on all PRs.

#### Testing

Before submitting a PR:
- Run tests to ensure existing functionality still works
- Add tests for new features you implement
- Chrome's headless driver is required for testing ([installation info](http://chromedriver.chromium.org/getting-started))

### Technology Stack

#### Library Versions

The Rust workspace lockfile is `rust/Cargo.lock`. The JavaScript and Python reference dependency versions are in `package-lock.json` and `uv.lock`.

#### Comparing Behavior

Use the Django reference suite and the HTTP parity tests when changing schema compatibility, ranking, pairing, publication, or public payloads. Run database tests against a disposable MySQL database. Use synthetic data for screenshots and service fixtures.

### Code Style

Follow the repository’s Rust formatting and Clippy checks. Use descriptive names and document behavior that is easy to change accidentally.

## Submitting Changes

### Pull Request Process

1. **Create a feature branch:**
   ```bash
   git checkout -b feature/your-feature-name
   ```

2. **Make your changes:**
   - Write clean, well-documented code
   - Add or update tests as needed
   - Ensure all tests pass
   - Run linting tools

3. **Commit your changes:**
   ```bash
   git add .
   git commit -m "Description of your changes"
   ```

4. **Push to your fork:**
   ```bash
   git push origin feature/your-feature-name
   ```

5. **Open a Pull Request:**
   - Provide a clear description of the changes
   - Reference any related issues
   - Ensure CI checks pass

### Pull Request Guidelines

- Keep PRs focused on a single feature or fix
- Include tests for new functionality
- Update documentation if needed
- Respond to review feedback promptly
- Ensure your code passes all CI checks

## Getting Help

- **Issues:** Post questions or report bugs on the [GitHub Issues page](https://github.com/MIT-Tab/mit-tab/issues)
- **APDA Tech Committee:** Contact the APDA tech committee for project-specific questions
- **Documentation:** Check the [user documentation](https://mit-tab.readthedocs.io/en/latest/) for tournament-related questions

---

Thank you for contributing to MIT-Tab! Your efforts help make debate tournaments run more smoothly.
