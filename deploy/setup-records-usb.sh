#!/usr/bin/env bash
set -euo pipefail

USER_NAME="${LUPI_USER:-lupi99}"
MOUNT_POINT="${LUPI_RECORDS_MOUNT:-/home/${USER_NAME}/records}"
LABEL="${LUPI_RECORDS_LABEL:-LUPI_RECORDS}"
SERVICE="${LUPI_SERVICE:-lumo-engine.service}"
DEVICE="${1:-}"

usage() {
    cat <<EOF
Usage:
  sudo $0 /dev/sda1
  sudo FORMAT=1 $0 /dev/sda1

Configures an ext4 USB recording volume for LUPI-3 at:
  ${MOUNT_POINT}

Pass the partition, not the whole disk. FORMAT=1 erases the target device.

Current block devices:
EOF
    lsblk -o NAME,SIZE,FSTYPE,LABEL,UUID,MOUNTPOINTS,MODEL || true
}

if [[ -z "${DEVICE}" || "${DEVICE}" == "-h" || "${DEVICE}" == "--help" ]]; then
    usage
    exit 2
fi

if [[ ! -b "${DEVICE}" ]]; then
    echo "Not a block device: ${DEVICE}" >&2
    usage
    exit 1
fi

if [[ "${EUID}" -ne 0 ]]; then
    SUDO="sudo"
else
    SUDO=""
fi

require_command() {
    if ! command -v "$1" >/dev/null 2>&1; then
        echo "Missing required command: $1" >&2
        exit 1
    fi
}

require_command blkid
require_command findmnt
require_command lsblk
require_command mkfs.ext4
require_command systemctl

fstype="$(${SUDO} blkid -s TYPE -o value "${DEVICE}" 2>/dev/null || true)"

if [[ "${fstype}" != "ext4" ]]; then
    if [[ "${FORMAT:-0}" != "1" ]]; then
        echo "Device ${DEVICE} has filesystem '${fstype:-none}', not ext4." >&2
        echo "To erase and format it for LUPI records, rerun with:" >&2
        echo "  sudo FORMAT=1 $0 ${DEVICE}" >&2
        exit 1
    fi

    echo "WARNING: this will erase ${DEVICE} and format it ext4."
    read -r -p "Type 'FORMAT ${DEVICE}' to continue: " confirmation
    if [[ "${confirmation}" != "FORMAT ${DEVICE}" ]]; then
        echo "Aborted." >&2
        exit 1
    fi
    ${SUDO} mkfs.ext4 -F -L "${LABEL}" "${DEVICE}"
fi

uuid="$(${SUDO} blkid -s UUID -o value "${DEVICE}")"
if [[ -z "${uuid}" ]]; then
    echo "Unable to read UUID from ${DEVICE}" >&2
    exit 1
fi

timestamp="$(date +%Y%m%d_%H%M%S)"
backup_dir=""

${SUDO} mkdir -p "${MOUNT_POINT}"

if ! findmnt -rn --target "${MOUNT_POINT}" >/dev/null 2>&1; then
    if [[ -n "$(find "${MOUNT_POINT}" -mindepth 1 -maxdepth 1 -print -quit 2>/dev/null || true)" ]]; then
        backup_dir="/home/${USER_NAME}/records.pre-usb.${timestamp}"
        ${SUDO} mkdir -p "${backup_dir}"
        ${SUDO} cp -a "${MOUNT_POINT}/." "${backup_dir}/"
        echo "Copied existing local records to ${backup_dir}"
    fi
fi

fstab_backup="/etc/fstab.lupi-backup.${timestamp}"
${SUDO} cp /etc/fstab "${fstab_backup}"

tmp_fstab="$(mktemp)"
awk '
    $0 == "# LUPI_RECORDS_BEGIN" { skip = 1; next }
    $0 == "# LUPI_RECORDS_END" { skip = 0; next }
    skip != 1 { print }
' /etc/fstab > "${tmp_fstab}"

{
    echo "# LUPI_RECORDS_BEGIN"
    echo "UUID=${uuid} ${MOUNT_POINT} ext4 defaults,noatime,nofail,x-systemd.device-timeout=10s 0 2"
    echo "# LUPI_RECORDS_END"
} >> "${tmp_fstab}"

${SUDO} cp "${tmp_fstab}" /etc/fstab
rm -f "${tmp_fstab}"

${SUDO} systemctl daemon-reload
${SUDO} mount "${MOUNT_POINT}"
${SUDO} chown "${USER_NAME}:${USER_NAME}" "${MOUNT_POINT}"
${SUDO} chmod 775 "${MOUNT_POINT}"

if [[ -n "${backup_dir}" ]]; then
    ${SUDO} cp -an "${backup_dir}/." "${MOUNT_POINT}/"
    ${SUDO} chown -R "${USER_NAME}:${USER_NAME}" "${MOUNT_POINT}"
    echo "Copied prior records onto USB volume without overwriting existing files."
fi

dropin_dir="/etc/systemd/system/${SERVICE}.d"
dropin_file="${dropin_dir}/records-usb.conf"
tmp_dropin="$(mktemp)"

cat > "${tmp_dropin}" <<EOF
[Unit]
RequiresMountsFor=${MOUNT_POINT}
EOF

${SUDO} mkdir -p "${dropin_dir}"
${SUDO} cp "${tmp_dropin}" "${dropin_file}"
rm -f "${tmp_dropin}"

${SUDO} systemctl daemon-reload

if ${SUDO} systemctl is-active --quiet "${SERVICE}"; then
    ${SUDO} systemctl restart "${SERVICE}"
fi

findmnt "${MOUNT_POINT}"
df -h "${MOUNT_POINT}"

echo
echo "USB records volume ready."
echo "Mount point: ${MOUNT_POINT}"
echo "fstab backup: ${fstab_backup}"
echo "systemd drop-in: ${dropin_file}"
