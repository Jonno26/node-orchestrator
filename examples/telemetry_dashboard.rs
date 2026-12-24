//
// Scan for available nodes (can use the ping command) and keep track of which nodes are online
// For the nodes that are online we will periodically poll the telemetry every 30s and retain the data in some sort of db
// Publish data to some frontend web ui tool
// Backend needs to store data for 1 week
// Every x amount of time re-run the ping command to see if any more nodes have popped online
// Web ui tool (use your frontend design skill) needs to be interactable so we can see
// which nodes are online (displayed as tiles with high level telemtry data on the tile). Each tile you can drill down for more detailed in depth stats.
// Each tile should have a green(online)/red(offline) indicator telling the user if the node is online (i.e responding to commands) or not. When you drill down to the tile you should be able to see
// how long each node has been online for. And the latest reply status from the node via gateway to a command (ACK/NACK(reason))
// Each tile in the web ui should allow me to enter a label (e.g. living room, bedroom, etc.)
// Should support more feature upgrades in the future (more sensors on each node being polled - gps, imu, etc).
