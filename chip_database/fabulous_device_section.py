"""Add the device section to a chip database of FABulous's `himbaechel_db` exporter."""

from eisenjoch.chipdb import add_fabulous_device_section

from chip_database.device_section_cli import run

if __name__ == "__main__":
    run(add_fabulous_device_section, description=__doc__)
