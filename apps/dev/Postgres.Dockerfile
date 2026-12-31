FROM postgres:17-alpine
USER postgres
# Only processes in this container can reach the Unix socket.
ENV POSTGRES_HOST_AUTH_METHOD=trust
CMD ["postgres", "-c", "listen_addresses="]
