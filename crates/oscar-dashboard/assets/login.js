'use strict';
// The sign-in page: explain a failed attempt, and sign in straight away
// when the address carries the token (#token=…, from Oscar's terminal).
(() => {
  const form = document.getElementById('login-form');
  const input = document.getElementById('token');
  const message = document.getElementById('message');
  const reasons = {
    token: 'That token is not right.',
    user: 'That user name or password is not right.',
    wait: 'Too many attempts; wait a few minutes.',
    origin: 'Refused: the request came from another site.',
  };

  const failed = new URLSearchParams(location.search).get('failed');
  if (failed && Object.prototype.hasOwnProperty.call(reasons, failed)) {
    message.textContent = reasons[failed];
    message.hidden = false;
  }
  const userBox = document.getElementById('user-login');
  if (failed === 'user' && userBox) {
    userBox.open = true;
    document.getElementById('user').focus();
    return;
  }

  if (location.hash.startsWith('#token=')) {
    let token = '';
    try {
      token = decodeURIComponent(location.hash.slice('#token='.length)).trim();
    } catch (_) {
      token = '';
    }
    // Drop the token from the address bar (and history) before anything else.
    history.replaceState(null, '', '/login');
    if (token) {
      input.value = token;
      form.submit();
      return;
    }
  }
  input.focus();
})();
