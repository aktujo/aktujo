# SPDX-License-Identifier: AGPL-3.0-or-later
# What the tests in virtual machines share: a private authority, a kernoid people sign in at, and a browser that does it.
{ lib }:

rec {
  # The certificates of a private authority, which all machines trust.
  certificates =
    pkgs:
    pkgs.runCommand "certificates" { nativeBuildInputs = [ pkgs.minica ]; } ''
      mkdir $out && cd $out
      for name in login docs; do
        minica --ca-cert ca.pem --ca-key ca.key --domains $name.example.org
      done
      chmod -R a+rX .
    '';

  proxy = pkgs: name: port: {
    services.caddy = {
      enable = true;
      virtualHosts."https://${name}".extraConfig = ''
        tls ${certificates pkgs}/${name}/cert.pem ${certificates pkgs}/${name}/key.pem
        reverse_proxy 127.0.0.1:${toString port}
      '';
    };
    networking.firewall.allowedTCPPorts = [ 443 ];
  };

  # A kernoid with Ada, at https://login.example.org.
  login =
    { pkgs, ... }:
    {
      imports = [ (proxy pkgs "login.example.org" 8080) ];
      virtualisation.memorySize = 2048;
      # For this test only.
      environment.etc."kernoid/secrets.env" = {
        mode = "0400";
        text = "KERNOID__ENCRYPTION__MAIN_KEY=000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f\n";
      };
      services.kernoid = {
        enable = true;
        environmentFiles = [ "/etc/kernoid/secrets.env" ];
        bootstrap = {
          host = "login.example.org";
          domain = "example.org";
          administrator = "ada@example.org";
        };
        settings = {
          blob.kind = "folder";
          # The machines' addresses are private ones, which kernoid does not reach otherwise.
          outbound.allow_private_networks = true;
        };
      };
    };

  # A program that signs in as Ada and prints the cookies.
  signIn =
    pkgs:
    pkgs.writers.writePython3Bin "sign-in"
      {
        libraries = [ pkgs.python3Packages.selenium ];
        flakeIgnore = [ "E501" ];
      }
      ''
        import sys
        from selenium import webdriver
        from selenium.common.exceptions import StaleElementReferenceException
        from selenium.webdriver.common.by import By
        from selenium.webdriver.firefox.options import Options
        from selenium.webdriver.firefox.service import Service
        from selenium.webdriver.support.ui import WebDriverWait

        options = Options()
        options.add_argument("--headless")
        options.binary_location = "/run/current-system/sw/bin/firefox"
        browser = webdriver.Firefox(options=options, service=Service("${lib.getExe pkgs.geckodriver}"))


        def until(what, condition):
            print(what, file=sys.stderr)
            WebDriverWait(browser, 60, ignored_exceptions=[StaleElementReferenceException]).until(lambda _: condition(), what)


        def use(css, action):
            """Waits for an element and clicks or fills it."""
            def used():
                found = [e for e in browser.find_elements(By.CSS_SELECTOR, css) if e.is_displayed() and e.is_enabled()]
                if found:
                    action(found[0])
                return bool(found)
            until(css, used)


        try:
            # The web app sends whoever is not signed in to kernoid.
            browser.get("https://docs.example.org/")
            use("input[name=address]", lambda e: e.send_keys("ada@example.org"))
            assert browser.current_url.startswith("https://login.example.org/"), browser.current_url
            use("button[type=submit]", lambda e: e.click())
            use("input[name=password]", lambda e: e.send_keys("correct horse battery staple"))
            use("button[type=submit]", lambda e: e.click())
            until("back at aktujo", lambda: browser.current_url.startswith("https://docs.example.org/"))
            print("; ".join(f"{c['name']}={c['value']}" for c in browser.get_cookies()))
        except Exception:
            print(browser.current_url, browser.find_element(By.TAG_NAME, "body").text, file=sys.stderr)
            raise
        finally:
            browser.quit()
      '';

  # For the test script: the machine `login` is the kernoid.
  python = ''
    def kernoid(command, given=""):
        return login.succeed(f"printf %s '{given}' | kernoid-admin {command}")


    def id_in(text):
        found = re.search(r"[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}", text)
        assert found, text
        return found.group()


    def registered(secret):
        """aktujo's application at kernoid, as docs/server.md says, and Ada's account with a password."""
        login.wait_until_succeeds("test -s /var/lib/kernoid/bootstrap")
        tenant = id_in(kernoid(f"tenant list {id_in(kernoid('instance list'))}"))
        ada = id_in(next(l for l in kernoid(f"account list {tenant}").splitlines() if "ada@example.org" in l))
        kernoid(f"account password {ada}", "correct horse battery staple")
        project = id_in(kernoid(f"project add {tenant} --name aktujo"))
        app = id_in(kernoid(
            f"app add {project} --name aktujo --secret-stdin --redirect-uri https://docs.example.org/auth/callback", secret
        ))
        kernoid(f"app set-options {app} --backchannel-logout-uri https://docs.example.org/auth/backchannel-logout")
        return app, ada
  '';
}
