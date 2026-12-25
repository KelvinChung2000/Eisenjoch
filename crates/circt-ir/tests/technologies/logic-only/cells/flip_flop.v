module \$flip_flop #(
	parameter START = 0
) (
	input RESET,
	input CLK, EN, RST, D,
	output reg Q
);
	initial Q = START;
	always @(posedge CLK)
		if (RST) Q <= RESET;
		else if (EN) Q <= D;
endmodule
