# Runs as root on the server. NexDesk sends it inside single quotes, so it must not contain any.
exec </dev/null
export LC_ALL=C DEBIAN_FRONTEND=noninteractive
echo nexdesk:start
if [ "$job" = restart ]; then shutdown -r now && echo nexdesk:sent; exit; fi
if [ "$job" = shutdown ]; then shutdown -h now && echo nexdesk:sent; exit; fi
command -v apt-get >/dev/null || { echo nexdesk:no-apt; exit; }
if [ -d /etc/pve ]; then pve=1 all=dist-upgrade; else pve=0 all="upgrade --with-new-pkgs"; fi
# Without this, a source that does not answer is only a warning, and the server looks up to date.
apt-get -o APT::Update::Error-Mode=any update || { echo nexdesk:failed; exit; }
if [ "$job" = install ]; then
    log=$(mktemp) || { echo nexdesk:failed; exit; }
    # Goes on alone if the connection breaks, because a stop halfway can leave the server broken.
    (trap "" HUP INT PIPE TERM
    exec apt-get -y -o APT::Status-Fd=1 -o DPkg::Lock::Timeout=60 -o Dpkg::Options::=--force-confdef -o Dpkg::Options::=--force-confold $all) >"$log" 2>&1 &
    tail -n +1 -f --pid=$! "$log"
    wait $!
    code=$?
    rm -f "$log"
    [ $code = 0 ] || { echo nexdesk:failed; exit; }
fi
plan=$(apt-get -s $all 2>&1) || { printf "%s\n" "$plan"; echo nexdesk:failed; exit; }
restart=0
[ -e /var/run/reboot-required ] && restart=1
if [ $pve = 1 ]; then
    # Proxmox does not make that file. The next start uses the pinned kernel, or else the newest.
    next=$(cat /etc/kernel/proxmox-boot-pin 2>/dev/null)
    [ -n "$next" ] || next=$(ls /boot | sed -n "s/^vmlinuz-//p" | sort -V | tail -n 1)
    [ -n "$next" ] && [ "$next" != "$(uname -r)" ] && restart=1
fi
echo "nexdesk:state $(printf "%s\n" "$plan" | grep -c "^Inst ") $restart $pve"
