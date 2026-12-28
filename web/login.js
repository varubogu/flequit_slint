// Who uses the page, and the access token to reach the server with.
//
// Logging in from a browser does not exist yet (`docs/ja/develop/design/data/
// web-app.md`, "ログインと承認"). Until then the page only starts where the server
// that hands it out also hands out a session, which the local preview does (see
// README.md).

export const logIn = async () => {
  const response = await fetch("./session.json", { cache: "no-store" });
  if (!response.ok) throw new Error("logging in from a browser is not available yet");
  return response.json();
};
