import pytest
from selenium.webdriver.common.by import By
from selenium.webdriver.support import expected_conditions as EC
from selenium.webdriver.support.ui import WebDriverWait
from mittab.libs.tests.test_case import BaseWebTestCase


@pytest.mark.django_db
class PairingARoundTestCase(BaseWebTestCase):
    """
    Test pairing a round, assigning judges, and enterring ballots
    """

    pytestmark = pytest.mark.django_db(transaction=True)
    fixtures = ["testing_db"]

    def test_pairing_round(self):
        self._login()
        self._visit("/pairings/status")

        self.browser.find_by_xpath("//a[contains(normalize-space(), 'Prepare Next Round')]").first.click()
        self.browser.find_by_xpath("//*[@value='Pair This Round']").first.click()

        WebDriverWait(self.browser.driver, 30).until(
            EC.element_to_be_clickable((By.ID, "assign-judges"))
        ).click()
        self._accept_confirm()

        assert self._wait_for_text("Round Status for Round 1")
        assert self._wait_for_text("Valid pairing")

        self.browser.find_by_xpath("//*[text()='Enter Ballot']").first.click()

        # Ranks dont correspond with winner
        self._enter_results(
            winner="OPP",
            pm={
                "first": True,
                "speaks": 28,
                "ranks": 1
            },
            mg={
                "first": False,
                "speaks": 28,
                "ranks": 2
            },
            lo={
                "first": True,
                "speaks": 28,
                "ranks": 3
            },
            mo={
                "first": False,
                "speaks": 28,
                "ranks": 4
            },
        )
        assert self._wait_for_text("Low Point Win!!")

        # Speaks dont correspond with winner
        self._enter_results(
            winner="GOV",
            pm={
                "first": True,
                "speaks": 28,
                "ranks": 1
            },
            mg={
                "first": False,
                "speaks": 27,
                "ranks": 4
            },
            lo={
                "first": True,
                "speaks": 28,
                "ranks": 2
            },
            mo={
                "first": False,
                "speaks": 28,
                "ranks": 3
            },
        )
        assert self._wait_for_text("Low Point Win!!")

        # Ranks dont correspond with speaks
        self._enter_results(
            winner="GOV",
            pm={
                "first": True,
                "speaks": 28,
                "ranks": 1
            },
            mg={
                "first": False,
                "speaks": 27,
                "ranks": 2
            },
            lo={
                "first": True,
                "speaks": 28,
                "ranks": 3
            },
            mo={
                "first": False,
                "speaks": 27,
                "ranks": 4
            },
        )
        assert self._wait_for_text(
            "These speaks are too high for the rank")

        # Invalid speaks (55 > max_speak of 50)
        # This will also trigger JavaScript warning (55 >= 34), so we need to accept that first
        self._enter_results(
            winner="GOV",
            pm={
                "first": True,
                "speaks": 55,
                "ranks": 1
            },
            mg={
                "first": False,
                "speaks": 26,
                "ranks": 2
            },
            lo={
                "first": True,
                "speaks": 26,
                "ranks": 3
            },
            mo={
                "first": False,
                "speaks": 26,
                "ranks": 4
            },
        )
        # Accept the JavaScript warning dialog about high speaks
        self._accept_confirm()
        # Then check for the server-side validation error
        assert self._wait_for_text("invalid speaker score", timeout=10)

        # Correct ballot
        self._enter_results(
            winner="GOV",
            pm={
                "first": True,
                "speaks": 28,
                "ranks": 1
            },
            mg={
                "first": False,
                "speaks": 28,
                "ranks": 2
            },
            lo={
                "first": True,
                "speaks": 28,
                "ranks": 3
            },
            mo={
                "first": False,
                "speaks": 28,
                "ranks": 4
            },
        )

        assert self._wait_for_text("GOV win")

        # The stats request must finish before teardown flushes tournament data.
        assert self.browser.is_text_not_present("Loading results...", wait_time=30)

    def test_speaks_warnings(self):
        """Test that high and low speaks trigger warnings via JavaScript"""
        self._login()
        self._visit("/pairings/status")

        self.browser.find_by_xpath("//a[contains(normalize-space(), 'Prepare Next Round')]").first.click()
        self.browser.find_by_xpath("//*[@value='Pair This Round']").first.click()

        WebDriverWait(self.browser.driver, 30).until(
            EC.element_to_be_clickable((By.ID, "assign-judges"))
        ).click()
        self._accept_confirm()

        assert self._wait_for_text("Round Status for Round 1")
        self.browser.find_by_xpath("//*[text()='Enter Ballot']").first.click()

        # Test high speaks warning (34 and above)
        self._wait()
        self.browser.find_by_xpath("//option[text()='GOV']").first.click()
        
        # Fill in debaters
        self.browser.find_by_xpath('//select[@name="pm_debater"]/option[2]').first.click()
        self.browser.find_by_xpath('//select[@name="mg_debater"]/option[3]').first.click()
        self.browser.find_by_xpath('//select[@name="lo_debater"]/option[2]').first.click()
        self.browser.find_by_xpath('//select[@name="mo_debater"]/option[3]').first.click()
        
        # Enter very high speaks (should trigger warning)
        self.browser.select("pm_ranks", 1)
        self.browser.fill("pm_speaks", 35)
        self.browser.select("mg_ranks", 2)
        self.browser.fill("mg_speaks", 28)
        self.browser.select("lo_ranks", 3)
        self.browser.fill("lo_speaks", 28)
        self.browser.select("mo_ranks", 4)
        self.browser.fill("mo_speaks", 28)
        
        self.browser.find_by_xpath("//*[@value='Save']").first.click()
        
        # Should get a JavaScript confirm dialog about high speaks
        # Accept it to proceed
        self._accept_confirm()
        
        assert self._wait_for_text("GOV win")
        
        # Enter another ballot to test low speaks
        self.browser.find_by_xpath("//*[text()='Enter Ballot']")[1].click()
        
        self._wait()
        self.browser.find_by_xpath("//option[text()='OPP']").first.click()
        
        # Fill in debaters
        self.browser.find_by_xpath('//select[@name="pm_debater"]/option[2]').first.click()
        self.browser.find_by_xpath('//select[@name="mg_debater"]/option[3]').first.click()
        self.browser.find_by_xpath('//select[@name="lo_debater"]/option[2]').first.click()
        self.browser.find_by_xpath('//select[@name="mo_debater"]/option[3]').first.click()
        
        # Enter very low speaks (should trigger warning)
        self.browser.select("pm_ranks", 4)
        self.browser.fill("pm_speaks", 24)
        self.browser.select("mg_ranks", 3)
        self.browser.fill("mg_speaks", 24)
        self.browser.select("lo_ranks", 1)
        self.browser.fill("lo_speaks", 24)
        self.browser.select("mo_ranks", 2)
        self.browser.fill("mo_speaks", 24)
        
        self.browser.find_by_xpath("//*[@value='Save']").first.click()
        
        # Should get a JavaScript confirm dialog about low speaks
        # Accept it to proceed
        self._accept_confirm()
        
        assert self._wait_for_text("OPP win")

        # The stats request must finish before teardown flushes tournament data.
        assert self.browser.is_text_not_present("Loading results...", wait_time=30)

    def _enter_results(self, **results):
        """
        Enters results for a ballot, where results are a dict in the following
        format:
         {
            "winner": String
            "pm": { "first": {Bool}, "speaks": {Float}, "ranks": {Int} }
            "mg": { "first": {Bool}, "speaks": {Float}, "ranks": {Int} }
            "lo": { "first": {Bool}, "speaks": {Float}, "ranks": {Int} }
            "mo": { "first": {Bool}, "speaks": {Float}, "ranks": {Int} }
        }
         the "first" option is true if the debater to select is the first debater
        in the drop-down
        """
        self._wait()
        self.browser.find_by_xpath(f"//option[text()='{results['winner']}']").first.click()

        positions = ["pm", "mg", "lo", "mo"]
        for position in positions:
            result_data = results[position]

            debater_name_index = 2 if result_data["first"] else 3
            debater_name_xpath = f'//select[@name="{position}_debater"]/option[{debater_name_index}]'
            self.browser.find_by_xpath(debater_name_xpath).first.click()

            if result_data.get("ranks"):
                self.browser.select(f"{position}_ranks", result_data["ranks"])
            if result_data.get("speaks"):
                self.browser.fill(f"{position}_speaks", result_data["speaks"])

        self.browser.execute_script("window.leaving = true")
        self.browser.find_by_xpath("//*[@value='Save']").first.click()
