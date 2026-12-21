# Scenario for headset-rig.sh: every state of the Headset page (window 1280x800 at 0,0; keys: Tab 15, Up 103, Left 105,
# Right 106, Down 108, Space 57, Enter 28, Esc 1).
FEAT='{"model":"SteelSeries Arctis Nova Pro Wireless","dial":true,"display":[128,64],"settings":[{"key":"sidetone","label":"Sidetone (hear your own voice)","min":0,"max":3,"names":["Off","Low","Medium","High"]},{"key":"anc","label":"Noise cancelling","min":0,"max":2,"names":["Off","Transparent","On"]}]}'
st() { echo "{\"model\":\"SteelSeries Arctis Nova Pro Wireless\",\"online\":$1,\"battery\":$2,\"micMuted\":$3,\"volume\":0.6,\"dial\":[0.9,0.8],\"activity\":0}"; }
ctl() { # state access asm
  hs ctl "{\"state\":$1,\"access\":\"$2\",\"features\":$FEAT,\"asm\":$3}"; }
tabs() { for _ in $(seq "$1"); do key 15; done; }

# --- list, every status
ctl "$(st true 0.72 false)" owner null;   shot 10-list-connected
ctl "$(st true 0.05 false)" owner null;   shot 11-list-battery-low
ctl "$(st true 0.72 true)" owner null;    shot 12-list-muted
ctl "$(st false null false)" owner null;  shot 13-list-off
ctl "$(st true 0.72 false)" owner null
# --- detail, keyboard only
tabs 6; key 57; shot 20-detail                          # Tab to the plugin row, Space opens it
tabs 1; key 57; shot 21-all-plugins-by-space        # Space on "All plugins" returns to the list
click 600 132
tabs 2; shot 22-focus-dial-switch
key 57; shot 23-dial-off                              # Space: dial off, display row dims
key 57
tabs 2; shot 24-focus-sidetone
key 108; shot 25-sidetone-down-1                      # Down: As it is -> Off
key 108; key 108; shot 26-sidetone-down-3             # Low, Medium
tabs 1; key 108; shot 27-anc-transparent
tabs 1; shot 28-focus-radios
key 106; shot 29-oled-ours                            # Right: FreeSeries screen (burn-in rows enabled)
key 106; shot 30-oled-dark
key 106; shot 31-oled-stock-wrapped
key 105; shot 32-oled-dark-wrapped-back
key 103; key 103; shot 33-oled-stock-up
tabs 1; key 57; shot 34-focus-shift-off
key 57
tabs 1; key 108; key 108; shot 35-idle-10min
key 103; key 103; key 103; key 103; key 103; key 103; shot 36-idle-1min
key 108; key 108; key 108; key 108; key 108; key 108; shot 37-idle-never
# --- states of the same page
ctl "$(st false null false)" owner null;  shot 40-detail-off
ctl "$(st true 0.72 true)" owner null;    shot 41-detail-muted
# --- access
ctl null noPermission null; shot 50-no-permission
ctl null monitor null;    shot 51-monitor
ctl null absent null;     shot 52-absent
# --- ASM, simulated (asm in the control file): take over, give back, a refusal
ctl "$(st true 0.72 false)" readOnly '{"takenOver":false,"delay":1.5,"err":null}'; shot 53-readonly
click 280 149; pause 500; shot 54-taking-over            # button busy "Taking over..."
pause 2500; shot 55-taken-over                           # access owner: notice + Give back, no Take over
click 280 149; pause 500; shot 56-giving-back
pause 2500; shot 57-given-back                           # readOnly again
ctl "$(st true 0.72 false)" readOnly '{"takenOver":false,"delay":0.2,"err":"another asm_takeover or asm_giveback is still running"}'
click 280 149; pause 800; shot 58-take-over-refused
# --- the real sandbox daemon answers asm_* and headset_setting (nothing is simulated for these)
ctl "$(st true 0.72 false)" readOnly null
rpc asm_status; rpc asm_giveback; rpc headset_setting '{"key":"sidetone","value":2}'; rpc headset_setting '{"key":"sidetone","value":"x"}'
tabs 1; key 57; pause 1500; shot 59-take-over-real-daemon   # keyboard: Tab to Take over, Space
