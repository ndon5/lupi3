import usb_cdc

try:
    import usb_midi

    usb_midi.disable()
except Exception:
    pass

usb_cdc.enable(console=False, data=True)
