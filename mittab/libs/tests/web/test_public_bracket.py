"""The public bracket is drawn from our own files, whatever outside servers do."""
from pathlib import Path
import socket

from django.conf import settings
from django.contrib.staticfiles.testing import StaticLiveServerTestCase
from django.core.cache import caches
from django.test import override_settings
from selenium import webdriver
from selenium.common.exceptions import StaleElementReferenceException
from selenium.webdriver.common.by import By
from selenium.webdriver.support import expected_conditions as EC
from selenium.webdriver.support.ui import WebDriverWait

from mittab.apps.tab.models import (
    BreakingTeam, Debater, Judge, Outround, Room, School, TabSettings, Team,
)
from mittab.libs.cacheing import cache_logic

SILENT_HOSTS = ("cdn.jsdelivr.net", "fonts.googleapis.com", "fonts.gstatic.com")


@override_settings(WEBPACK_LOADER={"DEFAULT": {
    "STATS_FILE": str(Path(settings.BASE_DIR) / "webpack-stats.json"),
    "BUNDLE_DIR_NAME": "webpack_bundles/",
}})
class PublicBracketWebTestCase(StaticLiveServerTestCase):
    def setUp(self):
        super().setUp()
        for clear in (caches["public"].clear, cache_logic.clear_cache):
            clear()
            self.addCleanup(clear)
        self._release_semifinals()
        # These connections open and then never get an answer, as on a network
        # that drops requests. A page that waits for one of them hangs.
        silent = socket.create_server(("127.0.0.1", 0))
        self.addCleanup(silent.close)
        address = f"127.0.0.1:{silent.getsockname()[1]}"
        rules = [f"MAP {host} {address}" for host in SILENT_HOSTS]
        rules += ["MAP * ~NOTFOUND", "EXCLUDE 127.0.0.1", "EXCLUDE localhost"]
        options = webdriver.ChromeOptions()
        options.add_argument("--headless=new")
        options.add_argument("--no-sandbox")
        options.add_argument("--window-size=1366,850")
        options.add_argument("--host-resolver-rules=" + ",".join(rules))
        options.page_load_strategy = "eager"
        self.driver = webdriver.Chrome(options=options)
        self.addCleanup(self.driver.quit)
        self.driver.set_page_load_timeout(20)
        self.wait = WebDriverWait(
            self.driver, 15, ignored_exceptions=[StaleElementReferenceException]
        )
        self.url = self.live_server_url + "/public/outrounds/0/"

    def _release_semifinals(self):
        for key, value in (("cur_round", 3), ("tot_rounds", 2),
                           ("var_teams_visible", 4), ("debaters_public", 1)):
            TabSettings.set(key, value)
        school = School.objects.create(name="Bracket School")
        teams = []
        for seed in range(1, 5):
            team = Team.objects.create(
                name=f"Bracket Team {seed}", school=school, seed=Team.UNSEEDED
            )
            team.debaters.add(
                Debater.objects.create(name=f"Bracket Speaker {seed}", novice_status=0)
            )
            BreakingTeam.objects.create(
                team=team, seed=seed, effective_seed=seed,
                type_of_team=BreakingTeam.VARSITY,
            )
            teams.append(team)
        semifinal = Outround.objects.create(
            num_teams=4, gov_team=teams[0], opp_team=teams[3],
            room=Room.objects.create(name="Bracket Room", rank=10),
        )
        semifinal.judges.add(Judge.objects.create(name="Bracket Judge", rank=9))
        Outround.objects.create(num_teams=4, gov_team=teams[1], opp_team=teams[2])

    def _open_tab(self, name):
        self.driver.find_element(By.ID, f"{name}-tab").click()

    def _wait_for_match(self, *names):
        def drawn(driver):
            for match in driver.find_elements(By.CSS_SELECTOR, "#bracket-view .match"):
                if all(name in match.text for name in names):
                    return match
            return False
        return self.wait.until(drawn, f"No match shows {names}")

    def test_bracket_opens_while_outside_servers_hang(self):
        self.driver.get(self.url)
        self.assertIn(
            "Bracket Team 1", self.driver.find_element(By.ID, "list-view").text
        )
        # The viewer arrives before anyone asks for it, so the tab opens at once.
        self.wait.until(lambda driver: driver.execute_script(
            "return Boolean(window.bracketsViewer)"
        ))

        self._open_tab("bracket-view")
        self._wait_for_match("Bracket Team 1", "Bracket Team 4")
        semifinals, final = self.driver.find_elements(
            By.CSS_SELECTOR, "#bracket-view .round"
        )
        # Only the viewer's own stylesheet puts the rounds side by side.
        self.assertGreater(
            final.location["x"], semifinals.location["x"] + semifinals.size["width"]
        )

        self.driver.find_element(By.ID, "name_display_toggle").click()
        self._wait_for_match("Bracket Speaker 1", "Bracket Speaker 4").click()
        popup = self.wait.until(
            EC.visibility_of_element_located((By.ID, "match-metadata-modal"))
        )
        for detail in ("Bracket Team 1", "Bracket Team 4", "Bracket Room",
                       "Bracket Judge"):
            self.assertIn(detail, popup.text)

    def test_missing_viewer_leaves_the_list_usable_and_retries(self):
        self.driver.execute_cdp_cmd("Network.enable", {})
        self.driver.execute_cdp_cmd(
            "Network.setBlockedURLs", {"urls": ["*bracketViewer*"]}
        )
        self.driver.get(self.url)
        self._open_tab("bracket-view")
        tab = self.driver.find_element(By.ID, "bracket-view-tab").text
        failed = EC.text_to_be_present_in_element(
            (By.ID, "brackets-viewer-container"),
            f"The bracket could not load. Select {tab} again to retry.",
        )
        self.wait.until(failed)
        self._open_tab("list-view")
        self.assertIn(
            "Bracket Team 1", self.driver.find_element(By.ID, "list-view").text
        )
        self._open_tab("bracket-view")
        self.wait.until(failed)

        # Do what the message says, on the tab that is already open. The page
        # has to react at once, or a slow retry looks like nothing happened.
        self.driver.execute_cdp_cmd("Network.setBlockedURLs", {"urls": []})
        self.assertEqual("Loading bracket...", self.driver.execute_script("""
            document.getElementById("bracket-view-tab").click();
            return document.getElementById("brackets-viewer-container").textContent;
        """))
        self._wait_for_match("Bracket Team 1", "Bracket Team 4")
