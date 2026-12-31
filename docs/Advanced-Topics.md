# Advanced Topics

MIT-Tab's TabSetting module allows tournaments to modify the internal logic of
how mit-tab works. This article will document ways that you can use tab settings
to improve your tournament.

## Modifying Tab Settings

The primary way to modify tab settings is through the **Settings Form** (accessible via Admin > Settings in the navigation menu). This form provides a user-friendly interface with descriptions for each setting, input validation, and organized sections.

![](img/tab_settings_form.png)

To use the settings form:
1. Navigate to Admin > Settings in the navigation menu
2. Locate the setting you want to modify in the organized sections
3. Read the description to understand what the setting controls
4. Enter your desired value
5. Click "Save Settings"

The form will validate your input and prevent errors or invalid values.

### Advanced: Using the Admin Interface

For advanced use cases or settings not yet available in the form, you can use the raw admin interface. Navigate to the admin interface in the navigation menu ("Admin" > "Admin Interface"), then click the "Tab settings" link.

![](img/nav_bar_admin.png)

You should now be on a page with the heading "Select tab settings to change" that looks like this:

![](img/tab_settings_admin.png)

To edit a tab setting, click on it and change the "value" attribute. To create a new tab setting, click the "Add tab settings" button in the top right corner. The "key" should be the (case-sensitive) name of the setting, and the "value" should be the desired value for the setting. Be careful with spelling and values when using this interface.

## Default Tab Settings

Below is a reference table of available settings. Most can be modified through the settings form; a few advanced settings may require using the admin interface.

```{eval-rst}
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------+
| Name                     | Default value | Purpose                                                                                                                                                                                                                                                                                                                                                                |
+==========================+===============+========================================================================================================================================================================================================================================================================================================================================================================+
| `cur_round`              | `1`           | Control the current round of the tournament. **Don't modify this**                                                                                                                                                                                                                                                                                                     |
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------+
| `tot_rounds`             | `5`           | Number of in-rounds at the tournament                                                                                                                                                                                                                                                                                                                                  |
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------+
| `min_speak`              | `0`           | The minimum speaker score allowed to be submitted by the tab staff                                                                                                                                                                                                                                                                                                     |
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------+
| `max_speak`              | `50`          | The maximum speaker score allowed to be submitted by the tab staff                                                                                                                                                                                                                                                                                                     |
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------+
| `max_eballot_speak`      | `35`          | The maximum speaker score allowed to be submitted by an e-ballot Note: This value will be allowed. In other words, if the value is `35`, a 35 does not have to be justified to tab staff but a 36 does                                                                                                                                                                 |
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------+
| `min_eballot_speak`      | `15`          | The minimum speaker score allowed to be submitted by an e-ballot Note: This value will be allowed. In other words, if the value is `15`, a 15 does not have to be justified to tab staff but a 14 does                                                                                                                                                                 |
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------+
| `decimal_speaks`         | `0`           | Controls the allowed precision for speaker points on ballots: `0` for whole numbers only, `1` for half points, `2` for one decimal digit, and `3` for two decimal digits                                                                                                                                                                                               |
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------+
| `lenient_late`           | `0`           | The latest round where people who do not show up are given average speaks instead of speaks of 0. This setting is applied whenever standings are computed, so changing it later also re-scores no-shows in earlier rounds.                                                                                                                                             |
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------+
| `pairing_released`       | `0`           | Check this to make pairings publicly visible, uncheck when they are not                                                                                                                                                                                                                                                                                                |
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------+
| `min_byes`               | `0`           | Minimum preliminary-round byes, plus one if needed for even pairings. Positive values prioritize the fewest prior byes, then lowest standings; round 1 uses the seed policy. Must not exceed checked-in teams. Zero preserves existing pairings.                                                                                                                       |
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------+
| `fair_bye`               | `1`           | `0` allows any seed; `1` allows free-seed or unseeded teams; `2` allows only unseeded teams. Empty groups fall back to the next lowest seed bucket.                                                                                                                                                                                                                    |
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------+
| `use_team_codes`         | `0`           | Legacy setting. Team codes are authentication tokens and are not displayed on pairings.                                                                                                                                                                                                                                                                                |
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------+
| `teams_public`           | `0`           | Check this to make the teams list publicly visible                                                                                                                                                                                                                                                                                                                     |
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------+
| `judges_public`          | `0`           | Check this to make the judges list publicly visible                                                                                                                                                                                                                                                                                                                    |
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------+
| `debaters_public`        | `1`           | Check this to make debaters publicly visible on the public teams list                                                                                                                                                                                                                                                                                                  |
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------+
| `team_codes_backend`     | `0`           | Legacy setting. Team codes are authentication tokens and are not displayed in staff views.                                                                                                                                                                                                                                                                             |
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------+
| `nov_teams_to_break`     | `4`           | The number of novice teams to be included in the break (exclusive of novice teams who are varsity breaking)                                                                                                                                                                                                                                                            |
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------+
| `var_teams_to_break`     | `8`           | The number of varsity teams to be included in the break.                                                                                                                                                                                                                                                                                                               |
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------+
| `nov_panel_size`         | `3`           | The number of judges on a novice outs panel.                                                                                                                                                                                                                                                                                                                           |
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------+
| `var_panel_size`         | `3`           | The number of judges on a varsity outs panel.                                                                                                                                                                                                                                                                                                                          |
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------+
| `var_teams_visible`      | `256`         | The number of teams above which the varsity outround is visible.  For example, if it were 8, quarterfinals and above would be visible, if it were 4, semifinals and above would be visible.                                                                                                                                                                            |
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------+
| `nov_teams_visible`      | `256`         | The number of teams above which the novice outround is visible.  For example, if it were 8, quarterfinals and above would be visible, if it were 4, semifinals and above would be visible.                                                                                                                                                                             |
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------+
| `outround_judge_priority`| `0`           | Controls how judges are prioritized when assigning varsity and novice outrounds together. `0` ("Varsity Wings") assigns varsity first, then novice with remaining judges. `1` ("Novice Chairs") assigns both together by panel slot and gives novice rounds the lower draft position each slot.                                                                        |
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------+
| `gov_opp_display`        | `0`           | A toggle to switch the outrounds view from displaying Gov and Opp (when checked) and Team 1 and Team 2 (when value is 2)                                                                                                                                                                                                                                               |
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------+
| `sidelock`               | `0`           | Check this to indicate you are side-locking outrounds. When checked, the gov opps for outrounds will not be random, but will adhere to sidelocks, and will be indicated on the pairing card, and bolded on the front-facing pairing display.                                                                                                                           |
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------+
| `choice`                 | `0`           | Check this to display who has choice, whether you would like this to be indicated on the pairing card, and bolded on the front-facing pairing display.                                                                                                                                                                                                                 |
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------+
| `enable_room_seeding`    | `1`           | Toggle to enable room seeding. When enabled, the best rooms go to the highest seeded rounds (best speaking teams).                                                                                                                                                                                                                                                     |
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------+
| `show_outrounds_bracket` | `0`           | Toggle to display the bracket view for outrounds. When enabled, users can switch between list view and bracket view for outround pairings on the outround pairing page.                                                                                                                                                                                                |
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------+
| `allow_rejudges`         | `0`           | Toggle to indicate whether or not rejudges are allowed. When unchecked (default), the system will avoid assigning judges to teams they've judged before. When checked, rejudges are allowed but still minimized by the assignment algorithm. The UI will always show a warning badge when a judge has seen a team before.                                              |
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------+
```

Use **Min byes** to reduce the judges and rooms needed for a preliminary round.
For example, with 8 checked-in teams and 3 judges, setting Min byes to 1 gives
2 teams byes and creates 3 debates, so pairing and judge assignment can proceed
with those 3 judges.

## Running a Tournament with a Non-Standard number of rounds

To run a tournament that has more/less than 5 rounds, change the value of the
`tot_rounds` setting to the number of rounds using the settings form. If you don't do this, the
gov/opp count optimization will not work, and pairings may get messed up.

## Dropping a Team with Average Speaks

By default, when teams forfeit, they are given speaks of 0 and ranks of 7.
To override this behavior, set the `lenient_late` tab setting to the last round number 
where forfeits should default to average speaks. For example, setting it to `1` would
default any forfeits in round 1 to use average speaks. Setting it to `4` would
make it the default behavior for rounds 1-4.

The setting is applied every time standings are computed, not when a round is
paired. Changing it later re-scores no-shows in earlier rounds too: lowering it
gives those teams 0 speaks again, and raising it gives earlier no-shows average
speaks. This changes standings, later pairings and the break, so pick a value
before the tournament starts. There is no per-team override.

(modifying-the-pairing-algorithm)=
## Modifying the Pairing Algorithm

The pairing algorithm uses creates minimum weight maximal matching algorithm to
create the round. You can read more about the algorithm used
[here](https://www.wikiwand.com/en/articles/Blossom_algorithm?upgrade=true). What this means is that
the pairing algorithm isn't a list of specific rules. Instead, it generates
every possible pairing for the round, gives a score to each pairing, and then
selects the pairings with the highest score. Penalties with the highest
magnitude are the "worst" penalties. Those with values closer to 0 are less
significant.

Most pairing-related settings can be adjusted through the settings form. The value of each penalty setting
must be negative or zero. Positive values will produce incorrect pairings.

Here are the settings you can create, along with their default values:

```{eval-rst}
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------+
| Tab setting name         | Default value | Description                                                                                                                                                |
+==========================+===============+============================================================================================================================================================+
| `power_pairing_multiple` | `-1`          | For each position that the pairing is shifted from the "ideal" power-pairing, it's multiplied by this number                                               |
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------+
| `high_opp_penalty`       | `0`           | One team will have to opp more than `half of the rounds + 1` (e.g. 4 opps at a 5 round tournament)                                                         |
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------+
| `high_gov_penalty`       | `-100`        | One team will have to gov more than `half of the rounds + 1` (e.g. 4 govs at a 5 round tournament)                                                         |
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------+
| `higher_opp_penalty`     | `-10`         | One team will have to opp more than `half of the rounds + 2` (e.g. 5 opps at a 5 round tournament)                                                         |
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------+
| `same_school_penalty`    | `-1000`       | Both teams are taking protection from the same school                                                                                                      |
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------+
| `hit_pull_up_before`     | `-10000`      | A team who has hit the pull-up already will hit the pull-up again. (Note: Teams that have already been pulled up will never be considered for the pull-up) |
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------+
| `hit_team_before`        | `-100000`     | The two teams in the pairing have already debated each other                                                                                               |
+--------------------------+---------------+------------------------------------------------------------------------------------------------------------------------------------------------------------+
```

So, if you wanted to change the penalties so that having 4 govs was half as
important as it usually is, you could change the value of `high_gov_penalty` to
`-50` using the settings form. If you wanted to make it not considered at all, you could change it to `0`.

Use **Round 1 bye goes to a random team of seed** under **Tab Policy** to choose
between any seed, free seed or unseeded, and unseeded. If no team belongs to the
selected group, the next lowest available seed bucket is used.


## Experimental challenge outs

Challenge outs are disabled by default. In **Settings → Tab Policy**, select
**Experimental: Challenge Each Round** or **Experimental: Challenge Once (Set Bracket)**
under `outround_pairing_mode` to enable them. Standard Bracket uses the existing
pairing and result-entry behavior and ignores stored challenge picks.

After breaking teams, a full power-of-two break of at least four teams waits for
staff to enter challenges. Follow **Enter Challenge Outs** on the outround pairing
page, save each announced matchup, then create the pairing. Challenge entry is a
staff workflow; teams do not submit choices through the team portal. After a
matchup is saved, both teams leave the available pool and the highest-seeded
remaining team challenges next. The final two teams are paired automatically.
If staff creates the pairing before entering every choice, the highest remaining
seed receives the lowest available unreserved opponent.
The top seed always challenges first.

Challenge Each Round accepts new picks each round; challenge order can use the
original break seeds or the previous round's effective seeds. Challenge Once
sets bracket slots in the first eligible round, then follows the standard bracket.
Upset winners inherit their opponent's bracket slot in both modes; original break
seeds remain unchanged. Partial breaks use standard pairings until a complete
power-of-two pool is available. Finals use standard pairings. Pairings and judges
still use the existing side, room, and judge-conflict rules.

Challenge picks and the challenge-once marker belong to the
current break. Rebreaking while Standard Bracket is selected does not carry old
challenge state into a later experimental break.
